// SPDX-License-Identifier: MIT

//! Confirm session actions and forward them to the compositor or logind.

use std::time::Instant;

use kylver_services::{IncomingNotification, NotificationUrgency, SessionPowerAction};

use crate::luau_host::LUAU_PANEL_SURFACE_ID;
use crate::surface::ShellAction;

use super::transport::HostTransport;
use super::{
    DEFAULT_SESSION_CONFIRM_COUNTDOWN_SECS, HostRuntime, MAX_SESSION_CONFIRM_COUNTDOWN_SECS,
    MENU_CONFIRM_MODAL_ID,
};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn dismiss_overlays_for_modal(&mut self) {
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        if self.panels.contains_key(LUAU_PANEL_SURFACE_ID) {
            self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
        } else {
            self.refresh_bar_popout_owners();
        }
        let launcher_id = self.launcher_panel_id.clone();
        if self
            .panels
            .get(&launcher_id)
            .is_some_and(|p| p.driver.is_visible())
        {
            self.handle_launcher_command("close", None);
        }
        self.dismiss_hdr_popover();
        self.dismiss_tooltip_at(Instant::now(), false);
    }

    fn confirm_power_actions_enabled(&self) -> bool {
        let ext_cfg = &self.latest_snapshot.config.extensions;
        for ext_id in ["kylver.menu-dialog", "kylver.power"] {
            if let Some(enabled) = ext_cfg
                .extension_settings_json(ext_id)
                .get("confirm_power_actions")
                .and_then(serde_json::Value::as_bool)
            {
                return enabled;
            }
        }
        self.latest_snapshot.config.launcher.confirm_power_actions
    }

    fn confirm_countdown_secs(&self) -> u64 {
        let ext_cfg = &self.latest_snapshot.config.extensions;
        for ext_id in ["kylver.menu-dialog", "kylver.power"] {
            let settings = ext_cfg.extension_settings_json(ext_id);
            for key in ["confirm_countdown_secs", "countdown_secs"] {
                if let Some(secs) = settings.get(key).and_then(serde_json::Value::as_u64) {
                    return secs.min(MAX_SESSION_CONFIRM_COUNTDOWN_SECS);
                }
            }
        }
        DEFAULT_SESSION_CONFIRM_COUNTDOWN_SECS
    }

    pub(super) fn request_session_action(
        &mut self,
        action: SessionPowerAction,
        skip_confirm: bool,
    ) {
        if action == SessionPowerAction::Lock {
            self.handle_action(ShellAction::RequestLock);
            return;
        }
        if skip_confirm || !self.confirm_power_actions_enabled() {
            self.handle_action(ShellAction::ExecuteSessionAction(action));
            return;
        }
        self.dismiss_overlays_for_modal();
        let countdown_secs = self.confirm_countdown_secs();
        let args = serde_json::json!({
            "mode": "confirm",
            "session_action": action.as_str(),
            "countdown_secs": countdown_secs,
        });
        self.handle_action(ShellAction::OpenModal {
            modal_id: MENU_CONFIRM_MODAL_ID.to_owned(),
            args,
        });
    }

    pub(super) fn execute_session_action(&mut self, action: SessionPowerAction) {
        match action {
            SessionPowerAction::Lock => {
                let _ = self.wayland.request_lock();
            }
            SessionPowerAction::Logout => {
                self.handle_action(ShellAction::QuitSession);
            }
            SessionPowerAction::Suspend
            | SessionPowerAction::Reboot
            | SessionPowerAction::Shutdown => {
                let hub = self.hub.clone();
                let power = hub.power().clone();
                drop(hub.runtime_handle().spawn(async move {
                    if let Err(err) = power.execute_session_action(action).await {
                        tracing::warn!(
                            target: super::LOG_TARGET,
                            action = action.as_str(),
                            error = %err,
                            "failed to execute session power action via logind"
                        );
                        let action_label = match action {
                            SessionPowerAction::Suspend => "Suspend",
                            SessionPowerAction::Reboot => "Reboot",
                            SessionPowerAction::Shutdown => "Shut Down",
                            SessionPowerAction::Lock => "Lock",
                            SessionPowerAction::Logout => "Log Out",
                        };
                        let _ = hub.notifications().ingest(IncomingNotification {
                            app_name: "Kylver Session".to_owned(),
                            app_icon: "dialog-error-symbolic".to_owned(),
                            summary: format!("{action_label} Failed"),
                            body: err.to_string(),
                            urgency: NotificationUrgency::Critical,
                            expire_timeout: 6000,
                            transient: true,
                            category: Some("system.power.error".to_owned()),
                            ..IncomingNotification::default()
                        });
                        hub.sync_service_snapshots();
                    }
                }));
            }
        }
    }

    pub(super) fn quit_session(&mut self) {
        if self.wayland.quit_session() {
            self.session_quit_requested = true;
            tracing::info!(target: super::LOG_TARGET, "sent quit_session to compositor; waiting for compositor disconnect");
        } else {
            tracing::warn!(
                target: super::LOG_TARGET,
                "quit_session unavailable on compositor transport; falling back to shell exit"
            );
            self.should_quit = true;
        }
    }
}
