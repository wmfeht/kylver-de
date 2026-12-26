// SPDX-License-Identifier: MIT

//! Dispatch shell actions and apply compositor, hardware and launcher preferences.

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
            ReloadTheme => {
                let _ = self.hub.reload_theme();
                self.wayland.reload_theme();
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
            LaunchApp {
                program,
                args,
                terminal,
            } => self.launch_app(program, args, terminal),
            file @ (OpenFile(_) | RemoveRecentFile(_)) => self.file_action(file),
            AnnotateScreenshot(path) => self.annotate_screenshot(path),
            pin @ (PinItem(_) | UnpinItem(_) | RestorePin(_)) => self.pin_action(pin),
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
            SimulateUserActivity => self.simulate_activity(),
            RequestRedraw => self.refresh_visible_panels(),
            CopyToClipboard { text, feedback } => self.copy_text(text, feedback),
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

    fn pin_action(&self, action: ShellAction) {
        match action {
            ShellAction::PinItem(id) => self.pin(&id),
            ShellAction::UnpinItem(id) => self.unpin(&id),
            ShellAction::RestorePin(removed) => self.restore_pin(&removed),
            _ => unreachable!("only pin actions are routed here"),
        }
    }

    fn pin(&self, id: &str) {
        if let Err(err) = self.hub.pin_item(id) {
            tracing::warn!(target: super::LOG_TARGET, item_id = %id, error = %err, "failed to pin launcher item");
        }
    }

    fn unpin(&self, id: &str) {
        if let Err(err) = self.hub.unpin_item(id) {
            tracing::warn!(target: super::LOG_TARGET, item_id = %id, error = %err, "failed to unpin launcher item");
        }
    }

    fn restore_pin(&self, removed: &kylver_services::RemovedPin) {
        if let Err(err) = self.hub.restore_pin(removed) {
            tracing::warn!(target: super::LOG_TARGET, item_id = %removed.id, error = %err, "failed to restore launcher pin");
        }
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
}
