// SPDX-License-Identifier: MIT

//! Hit testing and symmetric press/release routing for server-side decorations.

use super::{BTN_LEFT, NestedEventOutcome};
use crate::{
    ssd_input::{
        SsdCursorIcon, SsdHoverState, SsdPointerOutcome, has_obstructing_panel_at,
        has_override_redirect_at, route_ssd_button_press_with_policy,
    },
    state::KylverState,
    xwayland::ManagedWindow,
};
use kylver_core::{Action, WindowId};
use kylver_ssd::SsdNegotiationPolicy;
use smithay::desktop::PopupManager;

/// Tracks pointer button codes consumed on press by in-compositor SSD chrome so their matching
/// releases are also consumed (ending any active SSD grab and refreshing hover) instead of leaking
/// unmatched `wl_pointer::button(Released)` events to Wayland clients.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SsdButtonTracker {
    consumed_buttons: Vec<u32>,
}

impl SsdButtonTracker {
    /// Creates an empty [`SsdButtonTracker`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            consumed_buttons: Vec::new(),
        }
    }

    /// Records `button_code` as consumed by SSD chrome on press.
    pub fn record_consumed(&mut self, button_code: u32) {
        if !self.consumed_buttons.contains(&button_code) {
            self.consumed_buttons.push(button_code);
        }
    }

    /// Removes and returns `true` if `button_code` was previously consumed on press by SSD chrome.
    pub fn take_consumed(&mut self, button_code: u32) -> bool {
        if let Some(pos) = self
            .consumed_buttons
            .iter()
            .position(|&code| code == button_code)
        {
            let _ = self.consumed_buttons.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Clears all tracked SSD-consumed button codes (e.g. when the host window loses focus).
    pub fn clear(&mut self) {
        self.consumed_buttons.clear();
    }

    /// Returns `true` when no SSD-consumed buttons are currently held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.consumed_buttons.is_empty()
    }
}

pub(super) struct Decorations<'a> {
    pub(super) hover: &'a mut SsdHoverState,
    pub(super) buttons: &'a mut SsdButtonTracker,
    pub(super) policy: SsdNegotiationPolicy,
}

impl Decorations<'_> {
    fn refresh(&mut self, state: &KylverState) -> Option<SsdCursorIcon> {
        let hover_changed = if is_ssd_pointer_obstructed(state) {
            self.hover.clear()
        } else {
            let px = state.pointer_location.x as f32;
            let py = state.pointer_location.y as f32;
            self.hover
                .update_from_pointer_with_policy(state, px, py, self.policy)
        };
        hover_changed.then(|| self.hover.cursor_icon())
    }

    pub(super) fn moved(&mut self, state: &KylverState, outcome: &mut NestedEventOutcome) {
        outcome.ssd_cursor_icon = self.refresh(state);
    }

    pub(super) fn press(
        &mut self,
        state: &mut KylverState,
        button_code: u32,
        outcome: &mut NestedEventOutcome,
    ) {
        let mod_held = state.is_mod_held();
        if mod_held || is_ssd_pointer_obstructed(state) {
            return;
        }
        let px = state.pointer_location.x as f32;
        let py = state.pointer_location.y as f32;
        let SsdPointerOutcome::HandledAction {
            window_id,
            action,
            close_window,
            ..
        } = route_ssd_button_press_with_policy(state, px, py, button_code == BTN_LEFT, self.policy)
        else {
            return;
        };
        self.buttons.record_consumed(button_code);
        outcome.ssd_consumed = true;
        apply_chrome_action(state, window_id, close_window, action);
        if state.core.active_grab().is_some() && self.hover.clear() {
            outcome.ssd_cursor_icon = Some(SsdCursorIcon::Default);
        }
    }

    pub(super) fn release(
        &mut self,
        state: &mut KylverState,
        button_code: u32,
        outcome: &mut NestedEventOutcome,
    ) {
        if !self.buttons.take_consumed(button_code) {
            return;
        }
        outcome.ssd_consumed = true;
        if state.core.active_grab().is_some() {
            state.dispatch(Action::EndGrab);
        }
        // Releases while powered off still end grabs but never update hover.
        if outcome.needs_redraw {
            self.moved(state, outcome);
        }
    }
}

fn apply_chrome_action(
    state: &mut KylverState,
    window_id: WindowId,
    close_window: bool,
    action: Option<Action>,
) {
    if close_window {
        let _ = state.close_window(window_id);
    } else if let Some(act) = action {
        state.dispatch(act);
    }
}

fn pointer_reserved(state: &KylverState) -> bool {
    let modal = state.core.is_overview_active()
        || state.core.is_locked()
        || state.shell.exclusive_keyboard_surface().is_some();
    if modal || state.core.active_grab().is_some() {
        return true;
    }
    state.has_popup_grab() || state.dnd_active || state.has_active_pointer_constraint()
}

/// Returns `true` when pointer interactions at `state.pointer_location` must bypass in-compositor
/// SSD chrome (active window grab, popup/DnD grab, obstructing above-window shell panel, active
/// `xdg_popup`, or X11 override-redirect popup).
pub(super) fn is_ssd_pointer_obstructed(state: &KylverState) -> bool {
    if pointer_reserved(state) {
        return true;
    }
    let px = state.pointer_location.x;
    let py = state.pointer_location.y;

    // 1. Visible shell panels layered above managed windows (`Overlay`, `Top`, `Bar`).
    //    `Background` and `Bottom` panels sit behind windows and must not block SSD chrome.
    if has_obstructing_panel_at(state, px, py) {
        return true;
    }

    // 2. Alive X11 override-redirect windows (menus, tooltips, dropdowns).
    if has_override_redirect_at(state, px, py) {
        return true;
    }

    // 3. Active native Wayland `xdg_popup` surfaces (peek before computing insets so popup-free
    //    frames incur zero allocations).
    state
        .core
        .window_order()
        .iter()
        .any(|&id| popup_at_pointer(state, id))
}

fn popup_at_pointer(state: &KylverState, win_id: WindowId) -> bool {
    let Some(win) = state.core.window(win_id) else {
        return false;
    };
    if !state.core.is_workspace_key_visible(win.workspace_key()) {
        return false;
    }
    let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
        return false;
    };
    let mut popups = PopupManager::popups_for_surface(toplevel.wl_surface()).peekable();
    if popups.peek().is_none() {
        return false;
    }
    let (pose, offset_x, offset_y) =
        state
            .reconciler
            .visual_pose_ref(win_id)
            .unwrap_or((&win.desired_pose, 0.0, 0.0));
    let mut pose_rect = pose.rect;
    pose_rect.x += offset_x;
    pose_rect.y += offset_y;
    let insets = crate::ssd_input::window_content_insets(
        state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let content_rect = insets.content_rect(pose_rect);
    let win_x = content_rect.x.round() as i32;
    let win_y = content_rect.y.round() as i32;
    popups.any(|(popup, popup_loc)| {
        let geo = popup.geometry();
        let origin_x = f64::from(win_x + popup_loc.x);
        let origin_y = f64::from(win_y + popup_loc.y);
        let px = state.pointer_location.x;
        let py = state.pointer_location.y;
        px >= origin_x
            && py >= origin_y
            && px < origin_x + f64::from(geo.size.w.max(1))
            && py < origin_y + f64::from(geo.size.h.max(1))
    })
}
