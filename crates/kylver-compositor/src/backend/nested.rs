// SPDX-License-Identifier: MIT

//! Nested windowed dev backend (`winit` + `wgpu::Surface` Stage B pipeline).
//!
//! Runs `kylver` inside an existing host Wayland/X11 desktop session for rapid local iteration
//! without switching TTYs, presenting directly through the exact same Stage B single-pass
//! [`crate::backend::scene::StageBSceneHost`] + [`kylver_gpu::MemfdPanelHost`] (`InternalTexture`
//! mode) + `kylver-ssd` + frosted-glass backdrop blur pipeline as bare-metal DRM/KMS.
//!
//! This module is 100% safe Rust (zero `unsafe` blocks).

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

/// Applies a translated [`NestedEvent`] to [`KylverState`], [`SsdHoverState`], and
/// [`SsdButtonTracker`], routing SSD hover updates and pointer chrome actions while keeping
/// press/release pairs symmetric and respecting active grabs, `Mod+Drag`, popups, and obstructing
/// shell panels.
///
/// For stateful DPMS wake-keystroke grace and matching key-release suppression across multiple
/// events, use [`apply_nested_event_with_dpms`].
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

/// Applies a translated [`NestedEvent`] using a persistent [`DpmsController`] and monotonic
/// timestamp `now`, mirroring the bare-metal DRM backend's DPMS wake-on-input, non-waking
/// `KeyState::Released`/`ButtonState::Released` handling, locked `150 ms` wake-keystroke grace,
/// and matching wake-key release suppression.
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
    /// Translates a keyboard key press/release into [`NestedEvent::Input`], ignoring key repeats,
    /// synthetic presses, and unmapped physical keys.
    ///
    /// Synthetic [`ElementState::Released`] events (emitted by `winit` when the host window loses
    /// focus, e.g. on host `Alt+Tab`) are forwarded so held modifiers (`Alt`/`Super`) release
    /// cleanly and [`Self::pressed_key_count`] decrements accurately.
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

    /// Translates raw touch components `(id, phase, location, time_us)` into a [`NestedEvent`]
    /// (usable both from live `winit::event::WindowEvent::Touch` and deterministic unit tests).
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
