// SPDX-License-Identifier: MIT

use kylver_shell_core::CpuPanelRuntime;
use rune::PointerButton;

use crate::SettingsState;

/// Dispatches a pointer button event to `runtime`, arming post-frame outside-click cancellation
/// on pointer release (so Rune's `on_press` handlers run first during `step_frame`) and
/// cancelling immediately on press if a text input already holds focus.
pub fn dispatch_pointer_button(
    runtime: &mut CpuPanelRuntime<SettingsState>,
    x: f32,
    y: f32,
    button: PointerButton,
    pressed: bool,
) {
    let secondary_press = button == PointerButton::Secondary && pressed;
    if secondary_press && runtime.inspect_state(|s| s.bar_widget_drag.is_active()) {
        runtime.runtime_mut().cancel_pointer();
        let _ = runtime.update_state(|state, _| state.cancel_bar_widget_drag());
        return;
    }
    runtime.pointer_button(x, y, button, pressed);
    if pressed {
        let _ = runtime.update_state(|state, _| {
            if recording_conflicts_with_text_input(state) {
                state.cancel_recording_keybind();
                true
            } else {
                false
            }
        });
    } else {
        let _ = runtime.update_state(|state, _| {
            if state.recording_keybind.is_some() {
                state.pending_recording_cancel = Some(state.recording_generation);
            }
            false
        });
    }
}

fn recording_conflicts_with_text_input(state: &SettingsState) -> bool {
    state.recording_keybind.is_some() && state.has_focused_text_input()
}

/// Reconciles keybind recording state immediately after `CpuPanelRuntime::step_frame` drains
/// queued pointer events: cancels recording if a text input gained focus or if a pointer release
/// completed without hitting any keybind capture button.
pub fn reconcile_post_frame_recording(runtime: &mut CpuPanelRuntime<SettingsState>) -> bool {
    runtime.update_state(|state, _| {
        let cancel_for_focus = recording_conflicts_with_text_input(state);
        let cancel_for_outside_click =
            state
                .pending_recording_cancel
                .take()
                .is_some_and(|armed_gen| {
                    state.recording_keybind.is_some() && state.recording_generation == armed_gen
                });
        if cancel_for_focus || cancel_for_outside_click {
            state.cancel_recording_keybind();
            true
        } else {
            false
        }
    })
}
