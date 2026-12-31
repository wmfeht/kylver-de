// SPDX-License-Identifier: MIT

use crate::surface::{KeyboardMode, ShellAction};

use super::HostRuntime;
use super::transport::HostTransport;

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_action(&mut self, action: ShellAction) {
        use ShellAction::*;
        match action {
            nav @ (SwitchWorkspace(_)
            | SwitchWorkspaceOnOutput { .. }
            | CycleLayout
            | CycleLayoutOnOutput(_)
            | SetLayout(_)
            | SetLayoutOnOutput { .. }) => self.workspace_layout_action(nav),
            window @ (FocusWindow(_) | RetryResumeWindow(_) | CloseWindow(_) | ToggleFloat(_)) => {
                self.window_action(window)
            }
            ShowPanel(id) => self.request_action_panel_visibility(&id, true),
            HidePanel(id) => self.hide_retired_panel(&id),

            TogglePanel(id) => self.toggle_panel(&id),
            ToggleLauncher(route) => self.handle_launcher_command("toggle", route.as_deref()),
            ShowLauncher(route) => self.handle_launcher_command("show", route.as_deref()),
            HideLauncher => self.handle_launcher_command("close", None),
            SetPanelVisibility { id, visible } => {
                self.request_action_panel_visibility(&id, visible)
            }
            SetKeyboardMode { id, mode } => self.set_keyboard_mode(&id, mode),
            launch @ (LaunchApp { .. } | LaunchAppOnDiscreteGpu { .. }) => {
                self.dispatch_launch_action(launch)
            }
            file @ (OpenFile(_) | RemoveRecentFile(_)) => self.file_action(file),
            AnnotateScreenshot(path) => self.annotate_screenshot(path),
            pin @ (PinItem(_)
            | UnpinItem(_)
            | RestorePin(_)
            | MovePin { .. }
            | ReorderPin { .. }) => self.pin_action(pin),
            override_action @ (SetAppOverride { .. } | ClearAppOverride { .. }) => {
                self.app_override_action(override_action)
            }
            SetAppHidden { desktop_id, hidden } => {
                if let Err(err) = self.hub.set_app_hidden(&desktop_id, hidden) {
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        desktop_id = %desktop_id,
                        hidden,
                        error = %err,
                        "failed to update hidden launcher apps"
                    );
                }
            }
            ApplyThemePreset(preset) => self.apply_preset(&preset),
            OpenModal { modal_id, args } => self.open_modal(modal_id, args),
            OpenSettings(page) => self.open_settings(page),
            DismissPopout => self.dismiss_popout(),
            overlay @ (ShowTooltip { .. }
            | SyncBarTooltip { .. }
            | HideTooltip { .. }
            | OpenCaptureOverlay(_)
            | CloseCaptureOverlay
            | CaptureRequest { .. }) => self.overlay_action(overlay),
            hardware @ (SetNightLight { .. }
            | SetDpms { .. }
            | RequestLock
            | SwitchKeyboardLayout(_)
            | SetKeyboardLayoutIndex(_)) => self.hardware_action(hardware),
            RequestSessionAction {
                action,
                skip_confirm,
            } => self.request_session_action(action, skip_confirm),
            ExecuteSessionAction(action) => self.execute_session_action(action),
            other => self.misc_action(other),
        }
    }

    fn misc_action(&mut self, action: ShellAction) {
        use ShellAction::*;
        match action {
            ReloadTheme => {
                let _ = self.hub.reload_theme();
                self.wayland.reload_theme();
            }
            SyncCompositorTheme => self.wayland.reload_theme(),
            ReportLauncherDiagnostics(diagnostics) => {
                self.handle_launcher_diagnostics(diagnostics);
            }
            SimulateUserActivity => self.simulate_activity(),
            RequestRedraw => self.refresh_visible_panels(),
            CopyToClipboard { text, feedback } => self.copy_text(text, feedback),
            PasteToWindow { window_id, .. } => {
                let alive = self
                    .hub
                    .snapshot()
                    .compositor
                    .raw()
                    .windows
                    .iter()
                    .any(|w| w.id == window_id && !w.stashed);
                if alive && !self.wayland.paste_window(window_id) {
                    self.wayland.focus_window(window_id);
                }
            }
            RunCommand { command, terminal } => self.run_command(&command, terminal),
            Quit => self.should_quit = true,
            QuitSession => self.quit_session(),
            hdr @ (SetWindowHdr { .. }
            | SaveWindowHdr { .. }
            | ResetWindowHdr { .. }
            | SetOutputHdr { .. }
            | SetOutputHdrEnabled { .. }
            | ConfirmOutputHdr { .. }
            | SetHdrAbCompare { .. }) => self.hdr_action(hdr),
            _ => {}
        }
    }

    fn workspace_layout_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::SwitchWorkspace(id) => self.wayland.switch_workspace(id),
            ShellAction::SwitchWorkspaceOnOutput {
                output_name,
                workspace_id,
            } => self
                .wayland
                .switch_workspace_on_output(&output_name, workspace_id),
            ShellAction::CycleLayout => self.wayland.cycle_layout(),
            ShellAction::CycleLayoutOnOutput(output_name) => {
                self.wayland.cycle_layout_on_output(&output_name)
            }
            ShellAction::SetLayout(layout_id) => self.wayland.set_layout(&layout_id),
            ShellAction::SetLayoutOnOutput {
                output_name,
                layout_id,
            } => self.wayland.set_layout_on_output(&output_name, &layout_id),
            _ => unreachable!("only workspace/layout actions are routed here"),
        }
    }

    fn window_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::FocusWindow(id) => self.wayland.focus_window(id),
            ShellAction::RetryResumeWindow(id) => {
                let _ = self.wayland.retry_resume_window(id);
            }
            ShellAction::CloseWindow(id) => self.wayland.close_window(id),
            ShellAction::ToggleFloat(id) => self.wayland.toggle_float(id),
            _ => unreachable!("only window actions are routed here"),
        }
    }

    fn file_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::OpenFile(path) => self.open_file(path),
            ShellAction::RemoveRecentFile(path) => self.remove_recent_file(path),
            _ => unreachable!("only file actions are routed here"),
        }
    }

    fn hardware_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::SetNightLight {
                enabled,
                temperature_k,
                mode,
            } => {
                let _ = self.wayland.set_night_light(enabled, temperature_k, &mode);
            }
            ShellAction::SetDpms { mode, output_name } => {
                let _ = self.wayland.set_dpms(mode, output_name.as_deref());
            }
            ShellAction::RequestLock => {
                let _ = self.wayland.request_lock();
            }
            ShellAction::SwitchKeyboardLayout(delta) => {
                let _ = self.wayland.switch_keyboard_layout(delta);
            }
            ShellAction::SetKeyboardLayoutIndex(index) => {
                let _ = self.wayland.set_keyboard_layout_index(index);
            }
            _ => unreachable!("only hardware actions are routed here"),
        }
    }

    fn simulate_activity(&mut self) {
        let actions = self.idle_daemon.on_simulate_user_activity();
        self.execute_idle_actions(&actions);
        self.arm_idle_timers();
    }

    fn apply_preset(&self, preset: &str) {
        match self.hub.apply_theme_preset(preset) {
            Ok(_) => {
                self.wayland.reload_theme();
            }
            Err(err) => {
                tracing::warn!(target: super::LOG_TARGET, preset = %preset, error = %err, "failed to apply theme preset");
            }
        }
    }

    fn pin_action(&mut self, action: ShellAction) {
        let (op, result) = match action {
            ShellAction::PinItem(id) => ("pin", self.hub.pin_item(&id)),
            ShellAction::UnpinItem(id) => ("unpin", self.hub.unpin_item(&id)),
            ShellAction::RestorePin(removed) => ("restore", self.hub.restore_pin(&removed)),
            ShellAction::MovePin { item_id, delta } => ("move", self.hub.move_pin(&item_id, delta)),
            ShellAction::ReorderPin {
                item_id,
                target_id,
                after,
            } => ("reorder", self.hub.reorder_pin(&item_id, &target_id, after)),
            _ => unreachable!("only pin actions are routed here"),
        };
        self.report_pin_result(op, result);
    }

    fn app_override_action(&mut self, action: ShellAction) {
        let outcome = match action {
            ShellAction::SetAppOverride {
                desktop_id,
                override_value,
                generation,
            } => {
                let result = self.hub.set_app_override(&desktop_id, override_value);
                super::launcher::AppOverrideOutcome {
                    op: "set",
                    desktop_id,
                    generation,
                    result,
                }
            }
            ShellAction::ClearAppOverride {
                desktop_id,
                generation,
            } => {
                let result = self.hub.clear_app_override(&desktop_id);
                super::launcher::AppOverrideOutcome {
                    op: "clear",
                    desktop_id,
                    generation,
                    result,
                }
            }
            _ => unreachable!("only app override actions are routed here"),
        };
        self.report_app_override_result(outcome);
    }

    fn toggle_panel(&mut self, id: &str) {
        let currently_visible = self
            .panels
            .get(id)
            .is_some_and(|panel| panel.driver.is_visible());
        self.request_action_panel_visibility(id, !currently_visible);
    }

    fn set_keyboard_mode(&mut self, id: &str, mode: KeyboardMode) {
        if let Some(panel) = self.panels.get_mut(id) {
            panel.wayland.set_keyboard_interactivity(mode);
            panel.last_keyboard_mode = Some(mode);
        }
    }

    fn emit_launcher_conflict_notification(&self, sync_tag: String, summary: String) {
        let _ = self
            .hub
            .notifications()
            .ingest(kylver_services::IncomingNotification {
                app_name: "Kylver".to_owned(),
                app_icon: "dialog-warning-symbolic".to_owned(),
                summary: "Launcher provider conflict".to_owned(),
                body: summary,
                actions: vec![
                    kylver_services::LAUNCHER_CONFLICT_MANAGE_ACTION_KEY.to_owned(),
                    "Manage".to_owned(),
                ],
                urgency: kylver_services::NotificationUrgency::Normal,
                expire_timeout: 0,
                transient: true,
                category: Some("system.warning".to_owned()),
                sync_tag: Some(sync_tag),
                ..kylver_services::IncomingNotification::default()
            });
        self.hub.sync_service_snapshots();
    }

    fn handle_launcher_diagnostics(
        &mut self,
        diagnostics: kylver_services::LauncherProviderDiagnostics,
    ) {
        let active_keys = diagnostics.conflict_dedup_keys();
        for conflict in &diagnostics.conflicts {
            if self
                .notified_launcher_conflict_keys
                .insert(conflict.dedup_key())
            {
                self.emit_launcher_conflict_notification(
                    conflict.notification_sync_tag(),
                    conflict.summary.clone(),
                );
            }
        }
        self.notified_launcher_conflict_keys
            .retain(|key| active_keys.contains(key));
        self.launcher_provider_diagnostics = diagnostics;
    }

    fn dispatch_launch_action(&mut self, action: ShellAction) {
        let (program, args, terminal, desktop_id, discrete_gpu) = match action {
            ShellAction::LaunchApp {
                program,
                args,
                terminal,
                desktop_id,
            } => (program, args, terminal, desktop_id, false),
            ShellAction::LaunchAppOnDiscreteGpu {
                program,
                args,
                terminal,
                desktop_id,
            } => (program, args, terminal, desktop_id, true),
            _ => return,
        };
        self.launch_app_with_gpu(
            super::launcher::LaunchAppRequest {
                program,
                args,
                terminal,
                desktop_id,
            },
            discrete_gpu,
        );
    }
}
