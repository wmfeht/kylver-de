// SPDX-License-Identifier: MIT

//! Relayed launcher commands and their JSON replies.

use kylver_services::launcher::ResolvedRoute;
use kylver_shell_core::{ShellAction, ShellDispatcher};
use rune::Tx;
use serde_json::{Value, json};

use super::launch_recovery::{LaunchResultPayload, RemoveRecentPayload};
use super::routes::{canonical_key_for_resolved, canonical_key_for_route};
use super::{START_MENU_ID, StartMenuState, ViewMode};

struct ClipboardCopyResultPayload {
    text: String,
    feedback: String,
    ok: bool,
    error: Option<String>,
}

impl ClipboardCopyResultPayload {
    fn parse(raw: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| format!("invalid clipboard-result payload: {err}"))?;
        let text = value["text"]
            .as_str()
            .ok_or("clipboard-result missing string `text`")?
            .to_owned();
        let feedback = value["feedback"]
            .as_str()
            .ok_or("clipboard-result missing string `feedback`")?
            .to_owned();
        let ok = value["ok"]
            .as_bool()
            .ok_or("clipboard-result missing boolean `ok`")?;
        let error = value["error"].as_str().map(str::to_owned);
        Ok(Self {
            text,
            feedback,
            ok,
            error,
        })
    }
}

fn require_json_arg<'a>(action: &str, arg: Option<&'a str>) -> Result<&'a str, String> {
    arg.ok_or_else(|| format!("launcher `{action}` requires a JSON payload"))
}

pub struct CommandCall<'a> {
    pub action: &'a str,
    pub args: &'a [String],
    pub dispatcher: &'a ShellDispatcher,
}

impl StartMenuState {
    /// Handles a relayed `launcher_command` (`toggle`, `show`, `summon`, `close`, `hide`,
    /// `refresh`, `pin`, `unpin`, `clipboard-result`, `status`).
    ///
    /// # Errors
    /// Returns an error string when `action` is unrecognized or required arguments are missing.
    pub fn handle_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        self.handle_command_with_tx(
            CommandCall {
                action,
                args,
                dispatcher,
            },
            None,
        )
    }

    pub fn handle_command_with_tx(
        &mut self,
        call: CommandCall<'_>,
        tx: Option<&mut Tx>,
    ) -> Result<serde_json::Value, String> {
        let normalized = call.action.trim().to_ascii_lowercase();
        let route_arg = call.args.first().map(String::as_str);

        let result = match normalized.as_str() {
            "toggle" | "show" | "summon" => {
                Ok(self.show_command(route_arg, normalized == "toggle"))
            }
            "close" | "hide" => {
                self.hide_panel();
                Ok(json!({ "panel_id": START_MENU_ID, "visible": false }))
            }
            "refresh" => Ok(self.refresh_command()),
            // Invalid pin arguments return before draining already queued actions.
            "pin" | "unpin" => Ok(self.pin_command(&normalized, route_arg)?),
            "pin-result" => self.pin_result_command(route_arg),
            "app-override-result" => self.app_override_result_command(route_arg, tx),
            "customize" => self.customize_command(route_arg, tx),
            "clipboard-result" => self.clipboard_result_command(route_arg),
            "launch-result" => self.async_result_command("launch-result", route_arg),
            "remove-recent-result" => self.async_result_command("remove-recent-result", route_arg),
            "status" => Ok(self.status_json()),
            other => Err(format!("unknown launcher command `{other}`")),
        };

        self.drain_actions(call.dispatcher);
        result
    }

    fn show_command(&mut self, route: Option<&str>, toggle: bool) -> Value {
        let resolved = self.launcher.resolve_route(route.unwrap_or("root"));
        if let ResolvedRoute::ModalRedirect { modal_id, args } = resolved {
            return self.redirect_to_modal(modal_id, args);
        }
        if toggle && self.visible {
            let target_key = canonical_key_for_resolved(&resolved);
            if route.is_none() || self.matches_route(&target_key) {
                self.hide_panel();
                return json!({
                    "panel_id": START_MENU_ID,
                    "visible": false,
                    "action": "closed",
                    "route_key": target_key,
                });
            }
        }

        let was_visible = self.visible;
        self.apply_resolved_route(resolved, None);
        self.visible = true;
        if !was_visible {
            self.queue_action(ShellAction::ShowPanel(START_MENU_ID.to_owned()));
        }
        self.show_reply(toggle, was_visible)
    }

    fn show_reply(&self, toggle: bool, was_visible: bool) -> Value {
        if toggle {
            let action = if was_visible { "switched" } else { "opened" };
            return json!({
                "panel_id": START_MENU_ID,
                "visible": true,
                "action": action,
                "route": self.active_menu,
                "route_key": self.active_route_key,
            });
        }
        json!({
            "panel_id": START_MENU_ID,
            "visible": true,
            "route": self.active_menu,
            "route_key": self.active_route_key,
        })
    }

    fn matches_route(&self, key: &str) -> bool {
        self.active_route_key.as_deref() == Some(key) || self.current_route_key() == key
    }

    fn hide_panel(&mut self) {
        let was_visible = self.visible;
        self.on_hide();
        if was_visible {
            self.queue_action(ShellAction::HidePanel(START_MENU_ID.to_owned()));
        }
    }

    fn redirect_to_modal(&mut self, modal_id: String, args: Value) -> Value {
        let target_key = format!("modal:{modal_id}");
        if self.visible {
            self.hide_panel();
        }
        self.select_root();
        self.active_route_key = Some(canonical_key_for_route("root"));
        self.queue_action(ShellAction::open_modal_with_args(modal_id.clone(), args));
        json!({
            "panel_id": START_MENU_ID,
            "visible": false,
            "action": "modal_redirect",
            "modal_id": modal_id,
            "route_key": target_key,
        })
    }

    fn refresh_command(&mut self) -> Value {
        let saved = self.capture_selections();
        let outcome = self.rebuild_and_restore(saved);
        let can_clear_hint = !outcome.active_disappeared && !self.active_selection_invalidated();
        let launch_idle = matches!(
            self.launch_state,
            super::launch_recovery::LaunchRecoveryState::Idle
        );
        if can_clear_hint && launch_idle {
            self.clear_status_hint();
        }
        json!({
            "panel_id": START_MENU_ID,
            "refreshed": true,
            "apps": self.launcher.apps.len(),
            "windows": self.launcher.open_windows.len(),
            "recent": self.launcher.recent_files.len(),
        })
    }

    fn pin_result_command(&mut self, arg: Option<&str>) -> Result<Value, String> {
        let raw = require_json_arg("pin-result", arg)?;
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| format!("invalid pin-result payload: {err}"))?;
        let ok = value["ok"]
            .as_bool()
            .ok_or("pin-result missing boolean `ok`")?;
        if let Some(host_seq) = value.get("host_seq").and_then(Value::as_u64) {
            if host_seq != 0 && host_seq <= self.last_host_pin_seq {
                return Ok(json!({ "panel_id": START_MENU_ID, "ok": ok, "stale": true }));
            }
            self.last_host_pin_seq = host_seq;
        }
        let seq = value.get("seq").and_then(Value::as_u64);
        let authoritative_pins = value
            .get("pins")
            .and_then(|v| {
                serde_json::from_value::<Vec<kylver_services::launcher::PinEntry>>(v.clone()).ok()
            })
            .map(kylver_services::PinStore::from_entries);
        if ok {
            self.ack_pin_mutation(seq, authoritative_pins);
        } else {
            let err = value["error"].as_str().unwrap_or("failed to save pins");
            self.rollback_failed_pin_save_with(seq, authoritative_pins, err);
        }
        Ok(json!({ "panel_id": START_MENU_ID, "ok": ok }))
    }

    fn app_override_result_command(
        &mut self,
        arg: Option<&str>,
        tx: Option<&mut Tx>,
    ) -> Result<Value, String> {
        let raw = require_json_arg("app-override-result", arg)?;
        let payload = super::customize::AppOverrideResultPayload::parse(raw)?;
        let applied = self.apply_app_override_result(&payload, tx);
        Ok(json!({
            "panel_id": START_MENU_ID,
            "ok": payload.ok,
            "applied": applied,
        }))
    }

    fn customize_command(
        &mut self,
        arg: Option<&str>,
        tx: Option<&mut Tx>,
    ) -> Result<Value, String> {
        let Some(item_id) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err("launcher `customize` requires an item_id argument".to_owned());
        };
        let opened = self.open_customize_for_app(item_id, tx);
        Ok(json!({
            "panel_id": START_MENU_ID,
            "item_id": item_id,
            "opened": opened,
        }))
    }

    fn clipboard_result_command(&mut self, arg: Option<&str>) -> Result<Value, String> {
        let Some(raw) = arg else {
            return Err("launcher `clipboard-result` requires a JSON payload".to_owned());
        };
        let payload = ClipboardCopyResultPayload::parse(raw)?;
        let outcome = if payload.ok {
            Ok(())
        } else {
            Err(payload.error.as_deref().unwrap_or("clipboard copy failed"))
        };
        let applied = self.apply_clipboard_copy_result(&payload.text, &payload.feedback, outcome);
        Ok(json!({
            "panel_id": START_MENU_ID,
            "applied": applied,
            "ok": payload.ok,
        }))
    }

    fn async_result_command(&mut self, action: &str, arg: Option<&str>) -> Result<Value, String> {
        let raw = require_json_arg(action, arg)?;
        match action {
            "launch-result" => {
                let payload = LaunchResultPayload::parse(raw)?;
                let applied = self.apply_launch_result(&payload);
                Ok(json!({
                    "panel_id": START_MENU_ID,
                    "applied": applied,
                    "ok": payload.ok,
                    "visible": self.visible,
                }))
            }
            "remove-recent-result" => {
                let payload = RemoveRecentPayload::parse(raw)?;
                let applied = self.apply_remove_recent_result(&payload);
                Ok(json!({
                    "panel_id": START_MENU_ID,
                    "applied": applied,
                    "ok": payload.ok,
                    "removed": payload.removed,
                }))
            }
            other => Err(format!("unknown launcher command `{other}`")),
        }
    }

    fn pin_command(&mut self, action: &str, arg: Option<&str>) -> Result<Value, String> {
        let Some(item_id) = arg.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!("launcher `{action}` requires an item_id argument"));
        };
        let pinned = action == "pin";
        let changed = if pinned {
            self.pin_item(item_id)
        } else {
            self.unpin_item(item_id)
        };
        Ok(json!({
            "panel_id": START_MENU_ID,
            "item_id": item_id,
            "pinned": pinned,
            "changed": changed,
        }))
    }

    /// Returns a JSON summary of the launcher's current visibility, route, query, and counts.
    #[must_use]
    pub fn status_json(&self) -> serde_json::Value {
        let mode_label = if self.is_searching() {
            "search"
        } else {
            match self.mode {
                ViewMode::Home => "home",
                ViewMode::Browse { .. } => "browse",
            }
        };
        json!({
            "panel_id": START_MENU_ID,
            "visible": self.visible,
            "mode": mode_label,
            "route": self.active_menu,
            "route_key": self.active_route_key,
            "query": self.query.text,
            "pinned_count": self.pinned_tiles.len(),
            "match_count": self.current_item_count(),
        })
    }
}
