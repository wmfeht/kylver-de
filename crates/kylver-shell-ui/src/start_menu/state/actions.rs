// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_services::launcher::actions::parse_exec_argv;
use kylver_services::launcher::{DisplayRow, LauncherActionKind, OpenWindowEntry, PowerActionKind};
use kylver_shell_core::{ShellAction, ShellDispatcher};
use rune::Tx;

use super::launch_recovery::{LaunchRequest, LaunchTarget};
use super::selection::Pane;
use super::{RELOAD_THEME_ITEM_ID, StartMenuState, session_power_action_for};

pub(super) struct LaunchContext<'a> {
    pub(super) item_id: Option<&'a str>,
    pub(super) label: &'a str,
    pub(super) is_recent: bool,
    pub(super) shift_held: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowActionVerb {
    pub(crate) row_detail: String,
    pub(crate) action_label: String,
}

impl StartMenuState {
    pub(crate) fn row_action_verb(&self, row: &DisplayRow) -> RowActionVerb {
        if row.item_id == RELOAD_THEME_ITEM_ID {
            return RowActionVerb {
                row_detail: row.detail.clone(),
                action_label: "Reload Theme".to_owned(),
            };
        }
        match &row.action_kind {
            LauncherActionKind::LaunchApp { .. } => {
                let action_label = format!("Launch {}", row.label);
                let row_detail = if row.detail.is_empty() || row.detail.eq_ignore_ascii_case("Apps")
                {
                    action_label.clone()
                } else {
                    format!("Launch · {}", row.detail)
                };
                RowActionVerb {
                    row_detail,
                    action_label,
                }
            }
            LauncherActionKind::FocusWindow { window_id } => {
                self.focus_window_verb(row, *window_id)
            }
            _ => RowActionVerb {
                row_detail: row.detail.clone(),
                action_label: self.action_verb_for(&row.action_kind, &row.label),
            },
        }
    }

    pub(crate) fn selected_footer_title(&self) -> Option<String> {
        let label = match self.active_pane() {
            Pane::Search => self.selected_search_row()?.row.label.as_str(),
            Pane::Browse => {
                let idx = self.pane_selection(Pane::Browse)?;
                self.browse_rows.get(idx)?.label.as_str()
            }
            Pane::Menu => {
                let idx = self.pane_selection(Pane::Menu)?;
                self.tree_rows.get(idx)?.label.as_str()
            }
            Pane::Pinned => {
                let idx = self.pane_selection(Pane::Pinned)?;
                self.pinned_tiles.get(idx)?.label.as_str()
            }
        };
        let trimmed = label.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    pub(crate) fn selected_footer_short_verb(&self) -> Option<&'static str> {
        let verb = match self.active_pane() {
            Pane::Search => short_action_verb(&self.selected_search_row()?.row.action_kind),
            Pane::Browse => {
                let idx = self.pane_selection(Pane::Browse)?;
                short_action_verb(&self.browse_rows.get(idx)?.action_kind)
            }
            Pane::Menu => {
                let idx = self.pane_selection(Pane::Menu)?;
                let row = self.tree_rows.get(idx)?;
                if row.is_folder {
                    "Open"
                } else {
                    short_action_verb(&row.action_kind)
                }
            }
            Pane::Pinned => {
                let idx = self.pane_selection(Pane::Pinned)?;
                let tile = self.pinned_tiles.get(idx)?;
                if tile.item_id == RELOAD_THEME_ITEM_ID {
                    "Reload"
                } else {
                    short_action_verb(&tile.action_kind)
                }
            }
        };
        (!verb.is_empty()).then_some(verb)
    }

    #[cfg(test)]
    pub(crate) fn selected_footer_verb(&self) -> Option<String> {
        let label = match self.active_pane() {
            Pane::Search => {
                let entry = self.selected_search_row()?;
                self.row_action_verb(&entry.row).action_label
            }
            Pane::Browse => {
                let idx = self.pane_selection(Pane::Browse)?;
                let row = self.browse_rows.get(idx)?;
                self.row_action_verb(row).action_label
            }
            Pane::Menu => {
                let idx = self.pane_selection(Pane::Menu)?;
                self.menu_row_footer_verb(self.tree_rows.get(idx)?)
            }
            Pane::Pinned => {
                let idx = self.pane_selection(Pane::Pinned)?;
                let tile = self.pinned_tiles.get(idx)?;
                if tile.item_id == RELOAD_THEME_ITEM_ID {
                    "Reload Theme".to_owned()
                } else {
                    self.action_verb_for(&tile.action_kind, &tile.label)
                }
            }
        };
        (!label.is_empty()).then_some(label)
    }

    #[cfg(test)]
    fn menu_row_footer_verb(&self, row: &super::TreeRow) -> String {
        if row.is_folder {
            return "Open".to_owned();
        }
        if row.item_id == RELOAD_THEME_ITEM_ID {
            return "Reload Theme".to_owned();
        }
        if matches!(row.row_kind, super::TreeRowKind::RecentNotice(_)) {
            return match row.action_kind {
                LauncherActionKind::OpenSettings { .. } => "Open Launcher Settings".to_owned(),
                _ => String::new(),
            };
        }
        self.action_verb_for(&row.action_kind, &row.label)
    }

    fn action_verb_for(&self, action: &LauncherActionKind, label: &str) -> String {
        match action {
            LauncherActionKind::LaunchApp { .. } => format!("Launch {label}"),
            LauncherActionKind::FocusWindow { window_id } => {
                self.focus_window_action_label(*window_id, label, "")
            }
            LauncherActionKind::OpenFile { .. }
            | LauncherActionKind::OpenModal { .. }
            | LauncherActionKind::OpenSettings { .. }
            | LauncherActionKind::Submenu { .. }
            | LauncherActionKind::BuiltInRoute { .. } => format!("Open {label}"),
            LauncherActionKind::SwitchTheme { .. } => format!("Apply {label}"),
            LauncherActionKind::PowerAction { .. } => label.to_owned(),
            LauncherActionKind::CopyText { .. } => "Copy & Close".to_owned(),
            LauncherActionKind::RunCommand { command, terminal } => {
                format_run_command_verb(command, label, *terminal)
            }
            LauncherActionKind::None => String::new(),
        }
    }

    fn focus_window_verb(&self, row: &DisplayRow, window_id: u64) -> RowActionVerb {
        self.focus_window_verb_parts(window_id, &row.label, &row.detail)
    }

    fn focus_window_action_label(&self, window_id: u64, label: &str, detail: &str) -> String {
        self.focus_window_verb_parts(window_id, label, detail)
            .action_label
    }

    fn focus_window_verb_parts(
        &self,
        window_id: u64,
        fallback_label: &str,
        fallback_detail: &str,
    ) -> RowActionVerb {
        let Some(win) = self
            .launcher
            .open_windows
            .iter()
            .find(|entry| entry.window_id == window_id)
        else {
            let action_label = fallback_window_label(fallback_label, fallback_detail);
            return RowActionVerb {
                row_detail: action_label.clone(),
                action_label,
            };
        };
        let app_name = self.resolve_window_app_name(&win.app_id);
        let title = win.display_label();
        let qualifiers = self.window_qualifiers(win);
        let title_matches_app = app_name.is_empty() || title.eq_ignore_ascii_case(app_name);
        let row_target = if title_matches_app {
            title.as_str()
        } else {
            app_name
        };
        let row_detail = format!("Switch to {row_target} · {qualifiers}");
        let action_label = if title_matches_app {
            format!("Switch to {title} · {qualifiers}")
        } else {
            format!("Switch to {title} · {app_name} · {qualifiers}")
        };
        RowActionVerb {
            row_detail,
            action_label,
        }
    }

    fn window_qualifiers(&self, win: &OpenWindowEntry) -> String {
        let mut parts = vec![format!("Workspace {}", win.workspace_id)];
        if win.focused {
            parts.push("Focused".to_owned());
        } else if win.floating {
            parts.push("Floating".to_owned());
        }
        if self.is_duplicate_open_window(win) {
            parts.push(format!("Window #{}", win.window_id));
        }
        parts.join(" · ")
    }

    fn is_duplicate_open_window(&self, win: &OpenWindowEntry) -> bool {
        let key = win.identity_key();
        self.launcher
            .open_windows
            .iter()
            .filter(|other| other.identity_key() == key)
            .nth(1)
            .is_some()
    }

    fn resolve_window_app_name<'a>(&'a self, app_id: &'a str) -> &'a str {
        let trimmed = app_id.trim();
        if trimmed.is_empty() {
            return "";
        }
        self.launcher
            .apps
            .iter()
            .find(|app| {
                app.desktop_id.eq_ignore_ascii_case(trimmed)
                    || app
                        .startup_wm_class
                        .as_deref()
                        .is_some_and(|wm_class| wm_class.eq_ignore_ascii_case(trimmed))
            })
            .map_or(trimmed, |app| app.name.as_str())
    }
}

impl StartMenuState {
    pub fn queue_action(&mut self, action: ShellAction) {
        self.pending_actions.push(action);
    }

    pub fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        self.runtime_extras.async_dispatcher = Some(dispatcher.clone());
        let _ = self.poll_async_search();
        for action in self.pending_actions.drain(..) {
            dispatcher.dispatch(action);
        }
    }

    pub fn take_actions(&mut self) -> Vec<ShellAction> {
        std::mem::take(&mut self.pending_actions)
    }

    pub fn trigger_power_action(&mut self, action: PowerActionKind, tx: Option<&mut Tx>) {
        let session_action = session_power_action_for(action);
        let skip_confirm =
            !self.confirm_power_actions_enabled() || matches!(action, PowerActionKind::Lock);
        self.dismiss(tx);
        self.queue_action(ShellAction::RequestSessionAction {
            action: session_action,
            skip_confirm,
        });
    }

    pub fn trigger_reload_theme(&mut self) {
        self.set_status_hint("Reloaded theme");
        self.queue_action(ShellAction::ReloadTheme);
    }

    pub fn trigger_open_settings(&mut self, tx: Option<&mut Tx>) {
        self.queue_action(ShellAction::OpenSettings(None));
        self.dismiss(tx);
    }

    pub fn open_launcher_settings(&mut self, tx: Option<&mut Tx>) {
        self.dispatch_and_dismiss(ShellAction::OpenSettings(Some("launcher".to_owned())), tx);
    }

    pub fn open_updates_settings(&mut self, tx: Option<&mut Tx>) {
        self.dispatch_and_dismiss(ShellAction::OpenSettings(Some("updates".to_owned())), tx);
    }

    pub(super) fn open_file_path(
        &mut self,
        path: &Path,
        ctx: LaunchContext<'_>,
        tx: Option<&mut Tx>,
    ) {
        let path_str = path.to_string_lossy().into_owned();
        let label = if ctx.label.is_empty() {
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&path_str)
                .to_owned()
        } else {
            ctx.label.to_owned()
        };
        self.begin_launch_attempt(
            LaunchRequest {
                target: LaunchTarget::File {
                    path: path_str,
                    is_recent: ctx.is_recent,
                },
                label,
                origin_item_id: ctx.item_id,
            },
            tx,
        );
    }

    pub(super) fn execute_launcher_action(
        &mut self,
        action: LauncherActionKind,
        ctx: LaunchContext<'_>,
        tx: Option<&mut Tx>,
    ) {
        match action {
            LauncherActionKind::LaunchApp {
                app_id,
                exec,
                terminal,
            } => self.launch_app((&app_id, &exec, terminal), &ctx, tx),
            LauncherActionKind::FocusWindow { window_id } => {
                self.dispatch_and_dismiss(ShellAction::FocusWindow(window_id), tx);
            }
            LauncherActionKind::OpenFile { path } => self.open_file_path(&path, ctx, tx),
            LauncherActionKind::SwitchTheme { preset } => self.switch_theme(preset),
            LauncherActionKind::OpenModal { modal_id } => {
                self.dispatch_and_dismiss(ShellAction::open_modal(modal_id), tx);
            }
            LauncherActionKind::OpenSettings { page } => {
                self.dispatch_and_dismiss(ShellAction::OpenSettings(page), tx);
            }
            LauncherActionKind::PowerAction { action } => {
                self.trigger_power_action(action, tx);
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
                self.set_status_hint(feedback);
            }
            LauncherActionKind::RunCommand { command, terminal } => {
                let effective_terminal = terminal || ctx.shift_held;
                let label = command.trim().to_owned();
                self.begin_launch_attempt(
                    LaunchRequest {
                        target: LaunchTarget::Command {
                            command,
                            terminal: effective_terminal,
                        },
                        label,
                        origin_item_id: ctx.item_id,
                    },
                    tx,
                );
            }
            LauncherActionKind::None => {}
        }
    }

    pub(super) fn dispatch_and_dismiss(&mut self, action: ShellAction, tx: Option<&mut Tx>) {
        self.queue_action(action);
        self.dismiss(tx);
    }

    fn launch_app(
        &mut self,
        (app_id, exec, terminal): (&str, &str, bool),
        ctx: &LaunchContext<'_>,
        tx: Option<&mut Tx>,
    ) {
        let mut argv = parse_exec_argv(exec).into_iter();
        if let Some(program) = argv.next() {
            let label = if ctx.label.is_empty() {
                program.clone()
            } else {
                ctx.label.to_owned()
            };
            let desktop_id = (!app_id.trim().is_empty()).then(|| app_id.trim().to_owned());
            self.begin_launch_attempt(
                LaunchRequest {
                    target: LaunchTarget::App {
                        program,
                        args: argv.collect(),
                        terminal,
                        desktop_id,
                    },
                    label,
                    origin_item_id: ctx.item_id,
                },
                tx,
            );
        }
    }

    fn switch_theme(&mut self, preset: String) {
        // Wait for the hub's resolved look so the menu never flashes the untoned preset.
        self.active_theme_name = preset.clone();
        self.set_status_hint(format!("Applied theme {preset}"));
        self.rebuild_tree_rows();
        self.queue_action(ShellAction::ApplyThemePreset(preset));
    }
}

const fn short_action_verb(action: &LauncherActionKind) -> &'static str {
    match action {
        LauncherActionKind::LaunchApp { .. }
        | LauncherActionKind::OpenFile { .. }
        | LauncherActionKind::OpenModal { .. }
        | LauncherActionKind::OpenSettings { .. }
        | LauncherActionKind::Submenu { .. }
        | LauncherActionKind::BuiltInRoute { .. } => "Open",
        LauncherActionKind::FocusWindow { .. } => "Switch",
        LauncherActionKind::SwitchTheme { .. } => "Apply",
        LauncherActionKind::PowerAction { .. } => "Run",
        LauncherActionKind::CopyText { .. } => "Copy",
        LauncherActionKind::RunCommand { .. } => "Run",
        LauncherActionKind::None => "",
    }
}

fn format_run_command_verb(command: &str, label: &str, terminal: bool) -> String {
    let trimmed = command.trim();
    let target = if trimmed.is_empty() { label } else { trimmed };
    if terminal {
        format!("Run `{target}` in terminal")
    } else {
        format!("Run `{target}`")
    }
}

fn fallback_window_label(label: &str, detail: &str) -> String {
    if detail.is_empty() {
        format!("Switch to {label}")
    } else {
        format!("Switch to {label} · {detail}")
    }
}
