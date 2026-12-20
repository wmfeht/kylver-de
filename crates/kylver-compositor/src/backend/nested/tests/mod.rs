// SPDX-License-Identifier: MIT

use kylver_core::{Action, Rect, Size, WindowId};
use kylver_ssd::{SsdHitZone, SsdMetrics, SsdWindowState, compute_titlebar_layout};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState, KeyboardKeyEvent},
    reexports::wayland_server::Display,
};
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, MouseButton, MouseScrollDelta},
    keyboard::{KeyCode, NativeKeyCode, PhysicalKey},
};

use crate::state::ClientState;

use super::{ssd::is_ssd_pointer_obstructed, *};
use crate::{
    backend::scene::{OutputRenderTargetSpec, StageBSceneHost},
    dpms::DpmsController,
    ssd_input::{SsdCursorIcon, SsdHoverState},
    state::KylverState,
};
use kylver_core::DpmsMode;
use kylver_gpu::{GpuError, MemfdPanelHost, OutputTransform, VulkanHostContext};
use kylver_ssd::SsdNegotiationPolicy;
use smithay::backend::input::{
    AbsolutePositionEvent, Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent,
    InputEvent, Keycode, PointerAxisEvent, PointerButtonEvent, TouchEvent,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{event::TouchPhase, window::CursorIcon};

// Both mock clients use unit user data and handle events synchronously on their queue.
// Keep the Wayland dispatch boilerplate here so handlers receive just the protocol inputs.
macro_rules! dispatch_event {
    ($client:ty, $proxy:ty, $handler:ident) => {
        impl wayland_client::Dispatch<$proxy, ()> for $client {
            fn event(
                state: &mut Self,
                proxy: &$proxy,
                event: <$proxy as wayland_client::Proxy>::Event,
                _: &(),
                _: &wayland_client::Connection,
                queue: &wayland_client::QueueHandle<Self>,
            ) {
                state.$handler(proxy, event, queue);
            }
        }
    };
}

mod adapter;
mod dpms;
mod output;
mod pointer;
mod ssd;
mod surface;
mod touch;

fn create_test_state(output_size: Size) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-nested-unit-test".to_owned(),
        output_size,
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.nested_alt_mod = true;
    state.monitor_store = crate::monitors::MonitorConfigStore::in_memory();
    state.night_light = crate::night_light::NightLightManager::in_memory();
    (display, state)
}

fn add_floating_window(state: &mut KylverState, rect: Rect) -> WindowId {
    let id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id });
    state.dispatch(Action::SetFloatingRect { id, rect });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
    id
}

#[derive(Default)]
struct TestInput {
    hover: SsdHoverState,
    buttons: SsdButtonTracker,
    policy: SsdNegotiationPolicy,
}

impl TestInput {
    fn apply(&mut self, state: &mut KylverState, event: NestedEvent) -> NestedEventOutcome {
        apply_nested_event(
            event,
            state,
            &mut self.hover,
            &mut self.buttons,
            self.policy,
        )
    }
}

#[derive(Default)]
struct PoweredInput {
    input: TestInput,
    dpms: DpmsController,
}

impl PoweredInput {
    fn apply(
        &mut self,
        state: &mut KylverState,
        event: NestedEvent,
        now: Instant,
    ) -> NestedEventOutcome {
        apply_nested_event_with_dpms(
            event,
            state,
            &mut self.input.hover,
            &mut self.input.buttons,
            self.input.policy,
            &mut self.dpms,
            now,
        )
    }
}
