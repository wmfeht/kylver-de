// SPDX-License-Identifier: MIT

//! Shared status-bar IPC commands. The Rune host mirrors visibility in its surface context.

use crate::bar::chrome::{BarBackgroundMode, cycle_bar_background_mode};
use kylver_shell_core::{BarEdge, ShellAction, ShellDispatcher};
use serde_json::json;

pub(super) struct CommandTarget<'a> {
    pub(super) panel_id: &'a str,
    pub(super) visible: &'a mut bool,
    pub(super) context_visible: Option<&'a mut bool>,
    pub(super) edge: BarEdge,
    pub(super) background: BarBackgroundMode,
}

impl CommandTarget<'_> {
    pub(super) fn handle(
        self,
        action: &str,
        dispatcher: &ShellDispatcher,
        set_background: impl FnOnce(BarBackgroundMode),
    ) -> Result<serde_json::Value, String> {
        let command = action.trim().to_ascii_lowercase();
        let (visible, dispatch): (bool, fn(String) -> ShellAction) = match command.as_str() {
            "show" => (true, ShellAction::ShowPanel),
            "hide" => (false, ShellAction::HidePanel),
            "toggle" => (!*self.visible, ShellAction::TogglePanel),
            "cycle-background" => {
                let next = cycle_bar_background_mode(self.background);
                set_background(next);
                return Ok(json!({ "panel_id": self.panel_id, "background": next }));
            }
            "status" => {
                return Ok(json!({
                    "panel_id": self.panel_id,
                    "visible": *self.visible,
                    "edge": self.edge,
                    "background": self.background,
                }));
            }
            other => {
                return Err(format!(
                    "status bar `{}` does not handle command `{other}`",
                    self.panel_id
                ));
            }
        };
        *self.visible = visible;
        if let Some(ctx_visible) = self.context_visible {
            *ctx_visible = visible;
        }
        dispatcher.dispatch(dispatch(self.panel_id.to_owned()));
        Ok(json!({ "panel_id": self.panel_id, "visible": visible }))
    }
}
