//! Dispatch launcher actions, preserving the ordering of dismissal and shell requests.

use std::path::Path;

use kylver_kit::look::KylverLook;
use kylver_services::launcher::actions::parse_exec_argv;
use kylver_services::launcher::{LauncherActionKind, PowerActionKind};
use kylver_shell_core::{ShellAction, ShellDispatcher};
use rune::Tx;

use super::{StartMenuState, session_power_action_for};

impl StartMenuState {
    /// Queues a [`ShellAction`] to be drained into [`ShellDispatcher`] after the current event.
    pub fn queue_action(&mut self, action: ShellAction) {
        self.pending_actions.push(action);
    }

    /// Drains all queued [`ShellAction`]s directly into `dispatcher`.
    pub fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        for action in self.pending_actions.drain(..) {
            dispatcher.dispatch(action);
        }
    }

    /// Drains and returns all queued [`ShellAction`]s (useful in direct unit tests).
    pub fn take_actions(&mut self) -> Vec<ShellAction> {
        std::mem::take(&mut self.pending_actions)
    }

    /// Triggers a session/power action by [`PowerActionKind`], routing destructive actions
    /// (`Logout`, `Suspend`, `Reboot`, `Shutdown`) through the unified confirmation prompt when
    /// `self.config.confirm_power_actions` is enabled and executing `Lock` immediately.
    pub fn trigger_power_action(&mut self, action: PowerActionKind, tx: Option<&mut Tx>) {
        self.trigger_power_action_with_confirm(action, false, tx);
    }

    /// Triggers a session/power action by [`PowerActionKind`] with explicit confirmation bypass
    /// control (`skip_confirm = true` for `Lock`, `Shift+Enter`, `Shift`-click, or when
    /// `self.config.confirm_power_actions == false`).
    ///
    /// Dismisses the launcher first and emits [`ShellAction::RequestSessionAction`].
    pub fn trigger_power_action_with_confirm(
        &mut self,
        action: PowerActionKind,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let session_action = session_power_action_for(action);
        let effective_skip_confirm = skip_confirm
            || !self.config.confirm_power_actions
            || matches!(action, PowerActionKind::Lock);
        self.dismiss(tx);
        self.queue_action(ShellAction::RequestSessionAction {
            action: session_action,
            skip_confirm: effective_skip_confirm,
        });
    }

    /// Emits [`ShellAction::ReloadTheme`] and updates the footer feedback hint.
    pub fn trigger_reload_theme(&mut self) {
        self.status_hint = Some("Reloaded theme".to_owned());
        self.queue_action(ShellAction::ReloadTheme);
    }

    /// Emits [`ShellAction::OpenSettings`] (`None`) and dismisses the launcher.
    pub fn trigger_open_settings(&mut self, tx: Option<&mut Tx>) {
        self.queue_action(ShellAction::OpenSettings(None));
        self.dismiss(tx);
    }

    pub(super) fn open_file_path(&mut self, path: &Path, tx: Option<&mut Tx>) {
        self.queue_action(ShellAction::OpenFile(path.to_string_lossy().into_owned()));
        self.dismiss(tx);
    }

    pub(super) fn execute_launcher_action(
        &mut self,
        action: LauncherActionKind,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        match action {
            LauncherActionKind::LaunchApp { exec, terminal, .. } => {
                self.launch_app(&exec, terminal, tx)
            }
            LauncherActionKind::FocusWindow { window_id } => {
                self.dispatch_and_dismiss(ShellAction::FocusWindow(window_id), tx);
            }
            LauncherActionKind::OpenFile { path } => self.open_file_path(&path, tx),
            LauncherActionKind::SwitchTheme { preset } => self.switch_theme(preset),
            LauncherActionKind::OpenModal { modal_id } => {
                self.dispatch_and_dismiss(ShellAction::open_modal(modal_id), tx);
            }
            LauncherActionKind::OpenSettings { page } => {
                self.dispatch_and_dismiss(ShellAction::OpenSettings(page), tx);
            }
            LauncherActionKind::PowerAction { action } => {
                self.trigger_power_action_with_confirm(action, shift_held, tx);
            }
            LauncherActionKind::Submenu { target } => self.open_route(&target, tx),
            LauncherActionKind::BuiltInRoute { route } => self.open_route(route.as_str(), tx),
            LauncherActionKind::CopyText { value, feedback } => {
                self.dispatch_and_dismiss(
                    ShellAction::CopyToClipboard {
                        text: value,
                        feedback: feedback.clone(),
                    },
                    tx,
                );
                self.status_hint = Some(feedback);
            }
            LauncherActionKind::RunCommand { command, terminal } => {
                self.dispatch_and_dismiss(
                    ShellAction::RunCommand {
                        command,
                        terminal: terminal || shift_held,
                    },
                    tx,
                );
            }
        }
    }

    fn dispatch_and_dismiss(&mut self, action: ShellAction, tx: Option<&mut Tx>) {
        self.queue_action(action);
        self.dismiss(tx);
    }

    fn launch_app(&mut self, exec: &str, terminal: bool, tx: Option<&mut Tx>) {
        let mut argv = parse_exec_argv(exec).into_iter();
        if let Some(program) = argv.next() {
            self.dispatch_and_dismiss(
                ShellAction::LaunchApp {
                    program,
                    args: argv.collect(),
                    terminal,
                },
                tx,
            );
        }
    }

    fn switch_theme(&mut self, preset: String) {
        self.active_theme_name = preset.clone();
        if let Some((_, tokens)) = kylver_services::resolve_theme_default(&preset) {
            let prev_hover_width = self.look.scrollbar_hover_width;
            self.look =
                KylverLook::from_tokens(&tokens).with_scrollbar_hover_width(prev_hover_width);
        }
        self.status_hint = Some(format!("Applied theme {preset}"));
        self.rebuild_tree_rows();
        self.queue_action(ShellAction::ApplyThemePreset(preset));
    }
}
