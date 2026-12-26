// SPDX-License-Identifier: MIT

mod adapter;
mod bootstrap;
mod dpms;
mod event_loop;
mod gpu;
mod input;
mod output;
mod pointer;
mod render;
mod session;
mod ssd;
mod surface;
mod touch;

pub use adapter::*;
pub use bootstrap::run;
pub use dpms::{NestedDpmsRenderAction, plan_nested_dpms_render};
pub use input::NestedEventOutcome;
pub use output::{build_nested_output_render_spec, scale_factor_to_scale_120};
pub use pointer::*;
pub use ssd::SsdButtonTracker;
pub use surface::{
    SurfaceAcquireAction, SurfaceAcquireIssue, SurfaceRecoveryState, build_nested_surface_config,
    classify_surface_issue,
};
pub use touch::*;

const LOG_TARGET: &str = module_path!();

use crate::{dpms::DpmsController, ssd_input::SsdHoverState, state::KylverState};
use input::InputDispatch;
use kylver_ssd::SsdNegotiationPolicy;
use ssd::Decorations;
use std::time::Instant;
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, TouchPhase},
    keyboard::PhysicalKey,
};

pub fn apply_nested_event(
    event: NestedEvent,
    state: &mut KylverState,
    ssd_hover: &mut SsdHoverState,
    ssd_buttons: &mut SsdButtonTracker,
    ssd_policy: SsdNegotiationPolicy,
) -> NestedEventOutcome {
    let mut dpms = DpmsController::new();
    apply_nested_event_with_dpms(
        event,
        state,
        ssd_hover,
        ssd_buttons,
        ssd_policy,
        &mut dpms,
        Instant::now(),
    )
}

pub fn apply_nested_event_with_dpms(
    event: NestedEvent,
    state: &mut KylverState,
    ssd_hover: &mut SsdHoverState,
    ssd_buttons: &mut SsdButtonTracker,
    ssd_policy: SsdNegotiationPolicy,
    dpms: &mut DpmsController,
    now: Instant,
) -> NestedEventOutcome {
    InputDispatch {
        state,
        decorations: Decorations {
            hover: ssd_hover,
            buttons: ssd_buttons,
            policy: ssd_policy,
        },
        dpms,
    }
    .apply(event, now)
}

impl NestedInputAdapter {
    pub fn translate_keyboard_input(
        &mut self,
        physical_key: PhysicalKey,
        state: ElementState,
        repeat: bool,
        is_synthetic: bool,
        time_us: u64,
    ) -> Option<NestedEvent> {
        let synthetic_press = is_synthetic && state == ElementState::Pressed;
        if synthetic_press || repeat {
            return None;
        }
        self.key_event(physical_key, state, time_us)
    }

    #[must_use]
    pub fn translate_touch_parts(
        &self,
        id: u64,
        phase: TouchPhase,
        location: PhysicalPosition<f64>,
        time_us: u64,
    ) -> NestedEvent {
        let position = self.touch_position(winit_touch_id_to_slot(id), location, time_us);
        position.into_event(phase)
    }
}

#[cfg(test)]
pub(crate) use session::NestedActivationEnv;

#[cfg(test)]
mod tests;
