// SPDX-License-Identifier: MIT

//! Multi-finger touchpad gesture arbitration (compositor workspace/overview swipes and
//! `zwp_pointer_gestures_v1` client swipe/pinch/hold forwarding) on [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, CloseOverviewMode, GesturePhase};
use smithay::{
    input::pointer::{
        GestureHoldBeginEvent as PointerGestureHoldBeginEvent,
        GestureHoldEndEvent as PointerGestureHoldEndEvent,
        GesturePinchBeginEvent as PointerGesturePinchBeginEvent,
        GesturePinchEndEvent as PointerGesturePinchEndEvent,
        GesturePinchUpdateEvent as PointerGesturePinchUpdateEvent,
        GestureSwipeBeginEvent as PointerGestureSwipeBeginEvent,
        GestureSwipeEndEvent as PointerGestureSwipeEndEvent,
        GestureSwipeUpdateEvent as PointerGestureSwipeUpdateEvent,
    },
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
};

use super::{ActiveGestureOwner, ActiveSwipeGesture, KylverState, SwipeAxis};

pub(super) struct SwipeBeginInput {
    pub(super) fingers: u32,
    pub(super) time_ms: u32,
}

pub(super) struct SwipeEndInput {
    pub(super) cancelled: bool,
    pub(super) time_ms: u32,
}

struct SwipeSample {
    delta: Point<f64, Logical>,
    time_ms: u32,
}

struct SwipeKinematics {
    fingers: u32,
    locked_axis: Option<SwipeAxis>,
    cam_dx: f64,
    cam_dy: f64,
    vx: f64,
    vy: f64,
}

#[derive(Clone, Copy)]
enum ClientGestureKind {
    Pinch,
    Hold,
}

impl ClientGestureKind {
    const fn owner(self) -> ActiveGestureOwner {
        match self {
            Self::Pinch => ActiveGestureOwner::ClientPinch,
            Self::Hold => ActiveGestureOwner::ClientHold,
        }
    }
}

fn finish_swipe_phase(cancelled: bool) -> GesturePhase {
    if cancelled {
        GesturePhase::Cancel
    } else {
        GesturePhase::End
    }
}

fn overview_vertical_jump_delta(swipe: &ActiveSwipeGesture) -> Option<i32> {
    if swipe.locked_axis != Some(SwipeAxis::Vertical) || swipe.accum_dy.abs() <= 40.0 {
        return None;
    }
    Some(if swipe.accum_dy < 0.0 { 1 } else { -1 })
}

fn new_active_swipe(input: &SwipeBeginInput) -> ActiveSwipeGesture {
    ActiveSwipeGesture {
        fingers: input.fingers,
        accum_dx: 0.0,
        accum_dy: 0.0,
        last_time_ms: input.time_ms,
        vx: 0.0,
        vy: 0.0,
        locked_axis: None,
    }
}

fn lock_swipe_axis_if_needed(swipe: &mut ActiveSwipeGesture) {
    if swipe.locked_axis.is_some() {
        return;
    }
    if swipe.accum_dx.abs().max(swipe.accum_dy.abs()) < 8.0 {
        return;
    }
    swipe.locked_axis = Some(if swipe.accum_dy.abs() > swipe.accum_dx.abs() {
        SwipeAxis::Vertical
    } else {
        SwipeAxis::Horizontal
    });
}

fn advance_swipe_kinematics(
    swipe: &mut ActiveSwipeGesture,
    sample: &SwipeSample,
    x_sign: f64,
    lock_axis_enabled: bool,
) -> SwipeKinematics {
    const VEL_SMOOTHING: f64 = 0.35;
    let dt_ms = sample.time_ms.wrapping_sub(swipe.last_time_ms);
    swipe.last_time_ms = sample.time_ms;
    swipe.accum_dx += sample.delta.x;
    swipe.accum_dy += sample.delta.y;
    let cam_dx = -sample.delta.x * 2.0 * x_sign;
    let cam_dy = -sample.delta.y * 2.0;
    if dt_ms > 0 && dt_ms < 500 {
        let dt_s = f64::from(dt_ms) / 1000.0;
        swipe.vx = swipe.vx * (1.0 - VEL_SMOOTHING) + (cam_dx / dt_s) * VEL_SMOOTHING;
        swipe.vy = swipe.vy * (1.0 - VEL_SMOOTHING) + (cam_dy / dt_s) * VEL_SMOOTHING;
    }
    if lock_axis_enabled {
        lock_swipe_axis_if_needed(swipe);
    }
    SwipeKinematics {
        fingers: swipe.fingers,
        locked_axis: swipe.locked_axis,
        cam_dx,
        cam_dy,
        vx: swipe.vx,
        vy: swipe.vy,
    }
}

impl KylverState {
    fn select_swipe_gesture_owner(&self, input: &SwipeBeginInput) -> ActiveGestureOwner {
        if self.is_pointer_locked() {
            return ActiveGestureOwner::ClientSwipe;
        }
        let gestures = self.input_store.snapshot().config.gestures;
        if gestures.workspace_swipe_fingers > 0 && input.fingers == gestures.workspace_swipe_fingers
        {
            return ActiveGestureOwner::CompositorWorkspace;
        }
        if gestures.overview_swipe_fingers > 0 && input.fingers == gestures.overview_swipe_fingers {
            return ActiveGestureOwner::CompositorOverview;
        }
        ActiveGestureOwner::ClientSwipe
    }

    pub(super) fn handle_swipe_begin(&mut self, input: SwipeBeginInput) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked() || self.shell.is_capture_overlay_visible() {
            self.active_swipe = None;
            self.active_gesture_owner = None;
            return;
        }
        if self.active_gesture_owner.is_some() {
            self.cancel_active_gestures(SERIAL_COUNTER.next_serial(), input.time_ms);
        }
        let owner = self.select_swipe_gesture_owner(&input);
        if owner == ActiveGestureOwner::ClientSwipe && self.core.is_overview_active() {
            return;
        }
        self.active_gesture_owner = Some(owner);
        self.activate_swipe_owner(owner, &input);
    }

    fn activate_swipe_owner(&mut self, owner: ActiveGestureOwner, input: &SwipeBeginInput) {
        match owner {
            ActiveGestureOwner::CompositorWorkspace => {
                self.active_swipe = Some(new_active_swipe(input));
                if !self.core.is_overview_active() {
                    self.dispatch(Action::LayoutGesture {
                        phase: GesturePhase::Begin,
                        fingers: input.fingers,
                        dx: 0.0,
                        dy: 0.0,
                        vx: 0.0,
                        vy: 0.0,
                    });
                }
            }
            ActiveGestureOwner::CompositorOverview => {
                self.active_swipe = Some(new_active_swipe(input));
            }
            ActiveGestureOwner::ClientSwipe => {
                self.active_swipe = None;
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.pointer.clone();
                pointer.gesture_swipe_begin(
                    self,
                    &PointerGestureSwipeBeginEvent {
                        serial,
                        time: input.time_ms,
                        fingers: input.fingers,
                    },
                );
            }
            ActiveGestureOwner::ClientPinch | ActiveGestureOwner::ClientHold => {}
        }
    }

    fn dispatch_workspace_swipe_update(&mut self, kin: &SwipeKinematics, sample: &SwipeSample) {
        if !self.core.is_overview_active() {
            self.dispatch(Action::LayoutGesture {
                phase: GesturePhase::Update,
                fingers: kin.fingers,
                dx: kin.cam_dx as f32,
                dy: kin.cam_dy as f32,
                vx: kin.vx as f32,
                vy: kin.vy as f32,
            });
            return;
        }
        let horizontal_pan =
            self.core.overview().is_filtered() && kin.locked_axis == Some(SwipeAxis::Horizontal);
        if horizontal_pan && sample.delta.x != 0.0 {
            self.dispatch(Action::OverviewPanCamera(kin.cam_dx as f32));
        }
    }

    fn update_compositor_swipe(&mut self, owner: ActiveGestureOwner, sample: &SwipeSample) {
        let overview_active = self.core.is_overview_active();
        let invert_x = self
            .input_store
            .snapshot()
            .config
            .gestures
            .workspace_swipe_invert;
        let x_sign = if invert_x { -1.0 } else { 1.0 };
        let lock_axis_enabled = owner == ActiveGestureOwner::CompositorWorkspace && overview_active;
        let Some(swipe) = self.active_swipe.as_mut() else {
            return;
        };
        let kin = advance_swipe_kinematics(swipe, sample, x_sign, lock_axis_enabled);
        if owner == ActiveGestureOwner::CompositorWorkspace {
            self.dispatch_workspace_swipe_update(&kin, sample);
        }
    }

    pub(super) fn handle_swipe_update(&mut self, delta: Point<f64, Logical>, time_ms: u32) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked() {
            self.active_swipe = None;
            self.active_gesture_owner = None;
            return;
        }
        match self.active_gesture_owner {
            Some(ActiveGestureOwner::ClientSwipe) => {
                let pointer = self.pointer.clone();
                pointer.gesture_swipe_update(
                    self,
                    &PointerGestureSwipeUpdateEvent {
                        time: time_ms,
                        delta,
                    },
                );
            }
            Some(
                owner @ (ActiveGestureOwner::CompositorWorkspace
                | ActiveGestureOwner::CompositorOverview),
            ) => self.update_compositor_swipe(owner, &SwipeSample { delta, time_ms }),
            _ => {}
        }
    }

    fn finish_workspace_swipe(&mut self, swipe: ActiveSwipeGesture, input: &SwipeEndInput) {
        if !self.core.is_overview_active() {
            self.dispatch(Action::LayoutGesture {
                phase: finish_swipe_phase(input.cancelled),
                fingers: swipe.fingers,
                dx: 0.0,
                dy: 0.0,
                vx: swipe.vx as f32,
                vy: swipe.vy as f32,
            });
            return;
        }
        if input.cancelled || self.core.overview().is_filtered() {
            return;
        }
        if let Some(delta) = overview_vertical_jump_delta(&swipe) {
            self.dispatch(Action::OverviewJumpSection(delta));
        }
    }

    fn finish_overview_swipe(&mut self, swipe: ActiveSwipeGesture, input: &SwipeEndInput) {
        if input.cancelled {
            return;
        }
        let overview_active = self.core.is_overview_active();
        if swipe.accum_dy < -40.0 && !overview_active {
            self.dispatch(Action::OpenOverview);
        } else if swipe.accum_dy > 40.0 && overview_active {
            self.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            });
        }
    }

    pub(super) fn handle_swipe_end(&mut self, input: SwipeEndInput) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked() {
            self.active_swipe = None;
            self.active_gesture_owner = None;
            return;
        }
        match self.active_gesture_owner.take() {
            Some(ActiveGestureOwner::ClientSwipe) => {
                self.active_swipe = None;
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.pointer.clone();
                pointer.gesture_swipe_end(
                    self,
                    &PointerGestureSwipeEndEvent {
                        serial,
                        time: input.time_ms,
                        cancelled: input.cancelled,
                    },
                );
            }
            Some(ActiveGestureOwner::CompositorWorkspace) => {
                if let Some(swipe) = self.active_swipe.take() {
                    self.finish_workspace_swipe(swipe, &input);
                }
            }
            Some(ActiveGestureOwner::CompositorOverview) => {
                if let Some(swipe) = self.active_swipe.take() {
                    self.finish_overview_swipe(swipe, &input);
                }
            }
            _ => {
                self.active_swipe = None;
            }
        }
    }

    fn emit_client_gesture_begin(
        &mut self,
        kind: ClientGestureKind,
        input: &SwipeBeginInput,
        serial: Serial,
    ) {
        let pointer = self.pointer.clone();
        match kind {
            ClientGestureKind::Pinch => pointer.gesture_pinch_begin(
                self,
                &PointerGesturePinchBeginEvent {
                    serial,
                    time: input.time_ms,
                    fingers: input.fingers,
                },
            ),
            ClientGestureKind::Hold => pointer.gesture_hold_begin(
                self,
                &PointerGestureHoldBeginEvent {
                    serial,
                    time: input.time_ms,
                    fingers: input.fingers,
                },
            ),
        }
    }

    fn emit_client_gesture_end(
        &mut self,
        kind: ClientGestureKind,
        input: &SwipeEndInput,
        serial: Serial,
    ) {
        let pointer = self.pointer.clone();
        match kind {
            ClientGestureKind::Pinch => pointer.gesture_pinch_end(
                self,
                &PointerGesturePinchEndEvent {
                    serial,
                    time: input.time_ms,
                    cancelled: input.cancelled,
                },
            ),
            ClientGestureKind::Hold => pointer.gesture_hold_end(
                self,
                &PointerGestureHoldEndEvent {
                    serial,
                    time: input.time_ms,
                    cancelled: input.cancelled,
                },
            ),
        }
    }

    fn start_client_gesture(&mut self, kind: ClientGestureKind, input: SwipeBeginInput) {
        self.notify_user_activity(Instant::now());
        let allowed = !self.core.is_locked()
            && !self.core.is_overview_active()
            && self.input_store.snapshot().config.gestures.pinch_to_client;
        if !allowed {
            return;
        }
        if self.active_gesture_owner.is_some() {
            self.cancel_active_gestures(SERIAL_COUNTER.next_serial(), input.time_ms);
        }
        self.active_gesture_owner = Some(kind.owner());
        let serial = SERIAL_COUNTER.next_serial();
        self.emit_client_gesture_begin(kind, &input, serial);
    }

    fn finish_client_gesture(&mut self, kind: ClientGestureKind, input: SwipeEndInput) {
        self.notify_user_activity(Instant::now());
        if self.active_gesture_owner != Some(kind.owner()) {
            return;
        }
        self.active_gesture_owner = None;
        if self.core.is_locked() {
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        self.emit_client_gesture_end(kind, &input, serial);
    }

    /// Handles a touchpad pinch-begin event, forwarding to the focused Wayland client via
    /// `zwp_pointer_gestures_v1` when unlocked, outside overview, and `pinch_to_client` is enabled.
    pub fn handle_pinch_begin(&mut self, fingers: u32, time_msec: u32) {
        self.start_client_gesture(
            ClientGestureKind::Pinch,
            SwipeBeginInput {
                fingers,
                time_ms: time_msec,
            },
        );
    }

    /// Handles a touchpad pinch-update event when a client-owned pinch is active.
    pub fn handle_pinch_update(
        &mut self,
        delta: Point<f64, Logical>,
        scale: f64,
        rotation: f64,
        time_msec: u32,
    ) {
        self.notify_user_activity(Instant::now());
        if self.core.is_locked()
            || self.active_gesture_owner != Some(ActiveGestureOwner::ClientPinch)
        {
            return;
        }
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_update(
            self,
            &PointerGesturePinchUpdateEvent {
                time: time_msec,
                delta,
                scale,
                rotation,
            },
        );
    }

    /// Handles a touchpad pinch-end event when a client-owned pinch is active.
    pub fn handle_pinch_end(&mut self, cancelled: bool, time_msec: u32) {
        self.finish_client_gesture(
            ClientGestureKind::Pinch,
            SwipeEndInput {
                cancelled,
                time_ms: time_msec,
            },
        );
    }

    /// Handles a touchpad hold-begin event, forwarding to the focused Wayland client via
    /// `zwp_pointer_gestures_v1` when unlocked, outside overview, and `pinch_to_client` is enabled.
    pub fn handle_hold_begin(&mut self, fingers: u32, time_msec: u32) {
        self.start_client_gesture(
            ClientGestureKind::Hold,
            SwipeBeginInput {
                fingers,
                time_ms: time_msec,
            },
        );
    }

    /// Handles a touchpad hold-end event when a client-owned hold is active.
    pub fn handle_hold_end(&mut self, cancelled: bool, time_msec: u32) {
        self.finish_client_gesture(
            ClientGestureKind::Hold,
            SwipeEndInput {
                cancelled,
                time_ms: time_msec,
            },
        );
    }
}
