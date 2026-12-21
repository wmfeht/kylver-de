// SPDX-License-Identifier: MIT

//! Compositor snapshots, workspace and window commands, and input layout changes.

use kylver_luau::{
    BUILTIN_KEYBINDS, HostError, HostResult, KeybindOverrides, ServiceDomain, validate_chord,
};
use serde_json::{Value, json};

use super::arguments::{extract_str, extract_u64, parse_json_strict_i32, parse_json_strict_u32};
use super::{RealHostBridge, serialize_json, snapshot_domain_to_json};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn handle_compositor_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Compositor)
            }
            "input_snapshot" => serialize_json(&snap.compositor.raw().input),
            "workspaces" => serialize_json(snap.compositor.workspaces()),
            "outputs" => serialize_json(snap.compositor.outputs()),
            "windows" => serialize_json(&snap.compositor.visible_windows()),
            "active_window" => serialize_json(&snap.compositor.focused_window()),
            "active_layout" => Ok(json!(snap.compositor.active_layout())),

            "switch_workspace" => self.switch_workspace(&params),
            "cycle_layout" => {
                if let Some(output_name) =
                    extract_str(&params, &["output", "output_name", "monitor"])
                {
                    self.dispatcher
                        .dispatch(ShellAction::CycleLayoutOnOutput(output_name.to_owned()));
                } else {
                    self.dispatcher.dispatch(ShellAction::CycleLayout);
                }
                Ok(json!({"ok":true}))
            }
            "set_layout" => self.set_layout(&params),
            "switch_keyboard_layout" | "cycle_xkb_layout" => {
                let delta = parse_switch_keyboard_layout_delta(&params)?;
                self.dispatcher
                    .dispatch(ShellAction::SwitchKeyboardLayout(delta));
                Ok(json!({ "ok": true, "delta": delta }))
            }
            "set_keyboard_layout" | "set_xkb_layout" => {
                let index = parse_set_keyboard_layout_index(&params)?;
                self.dispatcher
                    .dispatch(ShellAction::SetKeyboardLayoutIndex(index));
                Ok(json!({ "ok": true, "index": index }))
            }

            "focus_window" => self.window_command(&params, method, ShellAction::FocusWindow),
            "close_window" => self.window_command(&params, method, ShellAction::CloseWindow),
            "toggle_float" => self.window_command(&params, method, ShellAction::ToggleFloat),
            "set_monitor" => super::monitor_settings::set_monitor(self, &snap, &params),
            "night_light_get" | "night_light_status" => super::night_light::status(&snap),
            "night_light_set" | "set_night_light" => self.set_night_light(&snap, &params),
            "toggle_night_light" => self.toggle_night_light(&snap),
            "brightness_list" => {
                let _ = self.hub.monitors().request_refresh_if_stale();
                serialize_json(&self.hub.monitors().entries())
            }

            "brightness_get" => self.brightness_get(&snap, &params),
            "brightness_set" => self.brightness_set(&snap, &params),
            "brightness_adjust" => self.brightness_adjust(&snap, &params),
            "monitor_snapshot" => serialize_json(&snap.monitor),
            "kbd_brightness_get" => self.kbd_brightness_get(&snap),
            "kbd_brightness_set" => self.kbd_brightness_set(&snap, &params),
            "kbd_brightness_adjust" => self.kbd_brightness_adjust(&snap, &params),
            "keybinds" => self.keybinds(),

            other => Err(HostError::Unsupported(format!(
                "service.compositor.{other}"
            ))),
        }
    }

    fn switch_workspace(&self, params: &Value) -> HostResult<Value> {
        let ws_id = extract_u64(params, &["workspace", "workspace_id", "id"])
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| {
                HostError::InvalidArgument("switch_workspace requires workspace id".to_owned())
            })?;
        if let Some(output_name) = extract_str(params, &["output", "output_name", "monitor"]) {
            self.dispatcher
                .dispatch(ShellAction::SwitchWorkspaceOnOutput {
                    output_name: output_name.to_owned(),
                    workspace_id: ws_id,
                });
        } else {
            self.dispatcher
                .dispatch(ShellAction::SwitchWorkspace(ws_id));
        }
        Ok(json!({ "ok": true, "workspace": ws_id }))
    }

    fn set_layout(&self, params: &Value) -> HostResult<Value> {
        let layout =
            extract_str(params, &["layout", "layout_id", "name", "id"]).ok_or_else(|| {
                HostError::InvalidArgument("set_layout requires layout name".to_owned())
            })?;
        if let Some(output_name) = extract_str(params, &["output", "output_name", "monitor"]) {
            self.dispatcher.dispatch(ShellAction::SetLayoutOnOutput {
                output_name: output_name.to_owned(),
                layout_id: layout.to_owned(),
            });
        } else {
            self.dispatcher
                .dispatch(ShellAction::SetLayout(layout.to_owned()));
        }
        Ok(json!({ "ok": true, "layout": layout }))
    }

    fn window_command(
        &self,
        params: &Value,
        method: &str,
        action: impl FnOnce(u64) -> ShellAction,
    ) -> HostResult<Value> {
        let win_id = extract_u64(params, &["window_id", "id"])
            .ok_or_else(|| HostError::InvalidArgument(format!("{method} requires window_id")))?;
        self.dispatcher.dispatch(action(win_id));
        Ok(json!({"ok":true,"window_id":win_id}))
    }

    fn keybinds(&self) -> HostResult<Value> {
        let live = self.hub.keybinds();
        if !live.is_empty() {
            return serialize_json(&live);
        }
        let overrides = if let Some(ref path) = self.keybinds_path {
            KeybindOverrides::load_from_path(path).unwrap_or_default()
        } else if self.offline_io_sandbox {
            KeybindOverrides::default()
        } else {
            KeybindOverrides::load_default()
        };
        let entries: Vec<Value> = BUILTIN_KEYBINDS
            .iter()
            .map(|spec| {
                let chord = overrides.effective_chord(spec.id, spec.default_chord);
                let overridden = match (validate_chord(spec.default_chord), validate_chord(chord)) {
                    (Ok(default_kc), Ok(active_kc)) => default_kc != active_kc,
                    _ => chord != spec.default_chord,
                };
                json!({
                    "id": spec.id,
                    "chord": chord,
                    "default_chord": spec.default_chord,
                    "label": spec.label,
                    "description": spec.description,
                    "category": spec.category.label(),
                    "overridden": overridden,
                })
            })
            .collect();
        Ok(Value::Array(entries))
    }
}

fn parse_switch_keyboard_layout_delta(params: &Value) -> HostResult<i32> {
    match params {
        Value::Null => Ok(1),
        Value::Object(map) => match map.get("delta") {
            Some(Value::Null) => Ok(1),
            Some(v) => parse_json_strict_i32(v, "switch_keyboard_layout delta"),
            None if map.is_empty() => Ok(1),
            None => Err(HostError::InvalidArgument(
                "switch_keyboard_layout expects optional finite 32-bit integer `delta`".to_owned(),
            )),
        },
        Value::Array(arr) => match arr.first() {
            None | Some(Value::Null) => Ok(1),
            Some(v) => parse_json_strict_i32(v, "switch_keyboard_layout delta"),
        },
        other => parse_json_strict_i32(other, "switch_keyboard_layout delta"),
    }
}

fn parse_set_keyboard_layout_index(params: &Value) -> HostResult<u32> {
    let raw = match params {
        Value::Object(map) => map.get("index").ok_or_else(|| {
            HostError::InvalidArgument(
                "set_keyboard_layout requires non-negative integer `index`".to_owned(),
            )
        })?,
        Value::Array(arr) => arr.first().ok_or_else(|| {
            HostError::InvalidArgument(
                "set_keyboard_layout requires non-negative integer `index`".to_owned(),
            )
        })?,
        Value::Null => {
            return Err(HostError::InvalidArgument(
                "set_keyboard_layout requires non-negative integer `index`".to_owned(),
            ));
        }
        other => other,
    };
    parse_json_strict_u32(raw, "set_keyboard_layout index")
}
