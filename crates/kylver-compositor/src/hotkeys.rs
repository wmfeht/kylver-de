// SPDX-License-Identifier: MIT

mod conflicts;
mod engine;
mod trigger;

pub use conflicts::trigger_conflicts_with_compositor;
pub use engine::{
    GlobalHotkeyEngine, HotkeyAction, HotkeyId, HotkeyInputOutcome, HotkeyScope,
    RegisterHotkeyRequest, RegisterHotkeyResult,
};
pub use trigger::{
    BTN_BACK, BTN_EXTRA, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE, BTN_TASK,
    HotkeyDenyReason, HotkeyModifiers, HotkeyTrigger, MOD_ALT_BIT, MOD_CTRL_BIT, MOD_SHIFT_BIT,
    MOD_SUPER_BIT, button_name, check_safe_trigger, is_auxiliary_mouse_button, is_dead_keysym,
    is_functional_keysym, is_keypad_keysym, is_modifier_keysym, is_primary_mouse_button,
    normalize_keysym, parse_button_token, parse_trigger_string, parse_trigger_string_with_mod_mode,
};

use kylver_protocol::ipc::AppHotkeySource;

use crate::state::KylverState;

impl KylverState {
    pub(crate) fn hotkey_scope(&self) -> HotkeyScope {
        HotkeyScope {
            locked: self.is_session_locked(),
            keyboard_shortcuts_inhibited: self
                .shortcuts_inhibit
                .is_active_for_seat(self.seat.name()),
            overview_active: self.core.is_overview_active(),
        }
    }

    pub(crate) fn register_app_hotkey(
        &mut self,
        req: RegisterHotkeyRequest,
        time_msec: u32,
    ) -> RegisterHotkeyResult {
        let kb = self.input_config().keyboard;
        let active_layout = self.core.active_layout_id().to_owned();
        let nested_alt_mod = self.nested_alt_mod;
        let registry = &self.workflow_registry;
        self.hotkeys.register(req, time_msec, |trigger| {
            trigger_conflicts_with_compositor(
                registry,
                &active_layout,
                &kb,
                nested_alt_mod,
                trigger,
            )
        })
    }

    pub(crate) fn dispatch_hotkey_actions(&mut self, actions: Vec<HotkeyAction>) {
        for action in actions {
            match action {
                HotkeyAction::Triggered {
                    id,
                    source,
                    app_id,
                    time_msec,
                    needs_activation_token,
                } => {
                    let token = if needs_activation_token && !self.is_session_locked() {
                        let app = (!app_id.is_empty()).then_some(app_id);
                        self.mint_external_activation_token(app)
                    } else {
                        String::new()
                    };
                    match source {
                        AppHotkeySource::XxHotkey => {
                            self.xx_hotkey.emit_triggered(id, time_msec, token);
                        }
                        AppHotkeySource::Portal => {
                            self.portal_bridge.emit_hotkey_activated(
                                id,
                                u64::from(time_msec),
                                token,
                            );
                        }
                    }
                }
                HotkeyAction::Released {
                    id,
                    source,
                    time_msec,
                } => match source {
                    AppHotkeySource::XxHotkey => self.xx_hotkey.emit_released(id, time_msec),
                    AppHotkeySource::Portal => {
                        self.portal_bridge
                            .emit_hotkey_deactivated(id, u64::from(time_msec));
                    }
                },
                HotkeyAction::Revoked {
                    id,
                    source,
                    reason,
                    message,
                } => match source {
                    AppHotkeySource::XxHotkey => self.xx_hotkey.emit_revoked(id, reason, message),
                    AppHotkeySource::Portal => {
                        self.portal_bridge.emit_hotkey_revoked(id, reason, message);
                    }
                },
            }
        }
    }

    pub(crate) fn cancel_active_hotkeys_for_lock(&mut self) {
        let now_ms = self.elapsed_ms();
        let actions = self.hotkeys.cancel_active_presses(now_ms);
        self.dispatch_hotkey_actions(actions);
    }

    pub(crate) fn reconcile_hotkeys_with_compositor_binds(&mut self) {
        let kb = self.input_config().keyboard;
        let active_layout = self.core.active_layout_id().to_owned();
        let nested_alt_mod = self.nested_alt_mod;
        let registry = &self.workflow_registry;
        let now_ms = self.elapsed_ms();
        let actions = self
            .hotkeys
            .reconcile_compositor_conflicts(now_ms, |trigger| {
                trigger_conflicts_with_compositor(
                    registry,
                    &active_layout,
                    &kb,
                    nested_alt_mod,
                    trigger,
                )
            });
        let changed = !actions.is_empty();
        self.dispatch_hotkey_actions(actions);
        if changed {
            self.push_shell_state_snapshot();
        }
    }

    pub fn revoke_app_hotkey(&mut self, raw_id: u64) -> bool {
        let now_ms = self.elapsed_ms();
        let actions = self.hotkeys.revoke(
            HotkeyId(raw_id),
            HotkeyDenyReason::Revoked,
            "revoked by user".to_owned(),
            now_ms,
        );
        if actions.is_empty() {
            return false;
        }
        self.dispatch_hotkey_actions(actions);
        self.push_shell_state_snapshot();
        true
    }
}

#[cfg(test)]
mod tests;
