// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, Direction, LayoutValue, MediaAction,
    NotificationAction,
};
use mlua::{Table, Value};

use super::json_codec::modal_args;
use crate::layout::lua_to_layout_value;

pub(super) fn parse_returned_actions(
    plugin_id: &str,
    value: Value,
    ctx: &super::WorkflowContext,
) -> mlua::Result<Option<Vec<Action>>> {
    match value {
        Value::Nil => Ok(None),
        Value::Table(tbl) => {
            // Allow returning either a single action table `{ type = "..." }` or a list of them.
            if tbl.get::<Option<String>>("type")?.is_some() {
                return Ok(Some(
                    parse_single_action(plugin_id, &tbl, ctx)?
                        .into_iter()
                        .collect(),
                ));
            }
            let mut out = Vec::new();
            for item in tbl.sequence_values::<Table>() {
                let action_tbl = item?;
                out.extend(parse_single_action(plugin_id, &action_tbl, ctx)?);
            }
            Ok(Some(out))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` handler must return nil or action table(s), got {}",
            other.type_name()
        ))),
    }
}

fn parse_single_action(
    plugin_id: &str,
    tbl: &Table,
    ctx: &super::WorkflowContext,
) -> mlua::Result<Option<Action>> {
    let kind: String = tbl.get("type")?;
    if kind == "minimize_focused" {
        return Ok(ctx.minimize_focused());
    }
    parse_action(plugin_id, tbl, &kind).map(Some)
}

fn parse_action(plugin_id: &str, tbl: &Table, kind: &str) -> mlua::Result<Action> {
    match kind {
        "open_settings" => Ok(Action::OpenSettings {
            page: tbl.get("page")?,
        }),
        "open_capture_overlay" => Ok(Action::OpenCaptureOverlay {
            mode: tbl.get("mode")?,
        }),
        "open_shell_modal" => parse_modal(plugin_id, tbl),
        "spawn" => parse_spawn(tbl),
        "resize_focused" => Ok(Action::ResizeFocused {
            dx: read_finite_f32(tbl, "dx", 0.0)?,
            dy: read_finite_f32(tbl, "dy", 0.0)?,
        }),
        "resize_master" => Ok(Action::ResizeMaster {
            delta: read_finite_f32(tbl, "delta", 0.0)?,
        }),
        "switch_workspace" => Ok(Action::SwitchWorkspace(tbl.get::<u32>("workspace")?.max(1))),
        "move_to_workspace" => Ok(Action::MoveFocusedToWorkspace(
            tbl.get::<u32>("workspace")?.max(1),
        )),
        "focus_workspace_delta" => Ok(Action::FocusWorkspaceDelta(tbl.get("delta")?)),
        "focus_direction" => Ok(Action::FocusDirection(parse_direction(plugin_id, tbl)?)),
        "move_direction" => Ok(Action::MoveDirection(parse_direction(plugin_id, tbl)?)),
        "layout_command" => parse_layout_command(tbl),
        "cycle_keyboard_layout" => Ok(Action::CycleKeyboardLayout {
            delta: keyboard_delta(tbl.get("delta")?)?,
        }),
        "set_keyboard_layout" => Ok(Action::SetKeyboardLayoutIndex(keyboard_index(
            tbl.get("index")?,
        )?)),
        "audio_volume_step" => Ok(Action::Audio(AudioAction::VolumeStep {
            delta_pct: parse_step(kind, tbl.get("delta_pct")?)?,
        })),
        "brightness_step" | "kbd_brightness_step" => {
            Ok(Action::Brightness(BrightnessAction::Step {
                target: if kind == "brightness_step" {
                    BrightnessTarget::Display
                } else {
                    BrightnessTarget::Keyboard
                },
                delta_pct: parse_step(kind, tbl.get("delta_pct")?)?,
            }))
        }
        other => parse_simple_action(plugin_id, other),
    }
}

fn parse_simple_action(plugin_id: &str, kind: &str) -> mlua::Result<Action> {
    match kind {
        "close_focused" => Ok(Action::CloseFocused),
        "focus_next" => Ok(Action::FocusNext),
        "focus_prev" => Ok(Action::FocusPrev),
        "swap_master" => Ok(Action::SwapMaster),
        "cycle_workspace_layout" => Ok(Action::CycleWorkspaceLayout),
        "toggle_floating" => Ok(Action::ToggleFocusedFloating),
        "toggle_launcher" => Ok(Action::ToggleLauncher),
        "open_wallpaper_picker" => Ok(Action::OpenWallpaperPicker),
        "next_wallpaper" => Ok(Action::NextWallpaper),
        "toggle_recording" => Ok(Action::ToggleScreenRecording),
        "lock_session" => Ok(Action::LockSession),
        "quit" => Ok(Action::Quit),
        "toggle_overview" => Ok(Action::ToggleOverview),
        "restore_last_minimized" => Ok(Action::RestoreLastMinimized),
        "stash_focused" => Ok(Action::StashFocused),
        "toggle_fullscreen" => Ok(Action::ToggleFullscreen),
        "switch_focus_floating_tiling" => Ok(Action::SwitchFocusBetweenFloatingAndTiling),
        "focus_workspace_previous" => Ok(Action::FocusWorkspacePrevious),
        "audio_toggle_mute" => Ok(Action::Audio(AudioAction::ToggleMute)),
        "audio_toggle_mic_mute" => Ok(Action::Audio(AudioAction::ToggleMicMute)),
        "media_play_pause" => Ok(Action::Media(MediaAction::PlayPause)),
        "media_play" => Ok(Action::Media(MediaAction::Play)),
        "media_pause" => Ok(Action::Media(MediaAction::Pause)),
        "media_next" => Ok(Action::Media(MediaAction::Next)),
        "media_prev" => Ok(Action::Media(MediaAction::Previous)),
        "media_stop" => Ok(Action::Media(MediaAction::Stop)),
        "notifications_toggle_dnd" => Ok(Action::Notifications(NotificationAction::ToggleDnd)),
        "notifications_dismiss" => Ok(Action::Notifications(NotificationAction::DismissLatest)),
        "notifications_dismiss_all" => Ok(Action::Notifications(NotificationAction::DismissAll)),
        "toggle_bar" => Ok(Action::ToggleBar),
        "open_power_menu" => Ok(Action::OpenPowerMenu),
        "toggle_hdr_popover" => Ok(Action::ToggleHdrPopover),
        "toggle_focused_output_hdr" => Ok(Action::ToggleFocusedOutputHdr),
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` returned unknown action type `{other}`"
        ))),
    }
}

fn parse_spawn(tbl: &Table) -> mlua::Result<Action> {
    let program: String = tbl.get("program")?;
    let mut args = Vec::new();
    if let Some(args_tbl) = tbl.get::<Option<Table>>("args")? {
        for item in args_tbl.sequence_values::<String>() {
            args.push(item?);
        }
    }
    Ok(Action::Spawn { program, args })
}

fn parse_layout_command(tbl: &Table) -> mlua::Result<Action> {
    let command: String = tbl.get("command")?;
    let mut args: BTreeMap<String, LayoutValue> = BTreeMap::new();
    if let Some(args_tbl) = tbl.get::<Option<Table>>("args")? {
        for pair in args_tbl.pairs::<String, Value>() {
            let (k, v) = pair?;
            args.insert(k, lua_to_layout_value(v, 0)?);
        }
    }
    Ok(Action::LayoutCommand { command, args })
}

fn parse_modal(plugin_id: &str, tbl: &Table) -> mlua::Result<Action> {
    let raw_id: String = tbl.get("modal_id")?;
    let modal_id = raw_id.trim().to_owned();
    if modal_id.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal requires a non-empty `modal_id`"
        )));
    }
    let args_json = modal_args(plugin_id, tbl.get("args")?)?;
    Ok(Action::OpenShellModal {
        modal_id,
        args_json,
    })
}

fn parse_direction(plugin_id: &str, tbl: &Table) -> mlua::Result<Direction> {
    let raw: String = tbl.get("dir")?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(Direction::Left),
        "right" => Ok(Direction::Right),
        "up" => Ok(Direction::Up),
        "down" => Ok(Direction::Down),
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` returned unknown direction `{other}`"
        ))),
    }
}

pub(super) fn read_finite_f32(table: &Table, key: &str, fallback: f32) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    let cast = val as f32;
    if !cast.is_finite() {
        return Ok(fallback);
    }
    Ok(cast)
}

// Constructors and raw action tables must enforce the same numeric bounds.
fn integer_in_range(value: f64, range: std::ops::RangeInclusive<f64>) -> bool {
    range.contains(&value) && value.fract() == 0.0
}

pub(super) fn parse_step(kind: &str, value: f64) -> mlua::Result<i8> {
    if !integer_in_range(value, -100.0..=100.0) {
        return Err(mlua::Error::RuntimeError(format!(
            "{kind}: `delta_pct` must be a finite integer in -100..=100, got {value}"
        )));
    }
    Ok(value as i8)
}

pub(super) fn keyboard_delta(delta: Option<f64>) -> mlua::Result<i32> {
    let Some(value) = delta else { return Ok(1) };
    if !integer_in_range(value, f64::from(i32::MIN)..=f64::from(i32::MAX)) {
        return Err(mlua::Error::RuntimeError(format!(
            "cycle_keyboard_layout: `delta` must be a finite 32-bit integer, got {value}"
        )));
    }
    Ok(value as i32)
}

pub(super) fn keyboard_index(value: f64) -> mlua::Result<u32> {
    if !integer_in_range(value, 0.0..=f64::from(u32::MAX)) {
        return Err(mlua::Error::RuntimeError(format!(
            "set_keyboard_layout: `index` must be a non-negative 32-bit integer, got {value}"
        )));
    }
    Ok(value as u32)
}
