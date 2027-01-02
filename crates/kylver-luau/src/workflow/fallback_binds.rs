// SPDX-License-Identifier: MIT

use super::WorkflowContext;
use crate::{DEFAULT_RESIZE_STEP_PX, DEFAULT_SCROLL_LAYOUT_ID};
use kylver_core::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, Direction, KeyChord, KeyModifiers,
    MediaAction,
};

pub(super) fn fallback_keybind(chord: &KeyChord, ctx: &WorkflowContext) -> Option<Vec<Action>> {
    let modifiers = chord.modifiers;
    let mod_only = KeyModifiers {
        mod_key: true,
        ..KeyModifiers::default()
    };
    if modifiers == mod_only && chord.key == "m" {
        return Some(ctx.minimize_focused().into_iter().collect());
    }
    let action = if modifiers == KeyModifiers::default() {
        hardware_key(&chord.key)
    } else if modifiers.mod_key {
        mod_key(chord, ctx)
    } else {
        None
    }?;
    Some(vec![action])
}

fn screenshot() -> Action {
    Action::OpenCaptureOverlay {
        mode: Some("screenshot".to_owned()),
    }
}

fn hardware_key(key: &str) -> Option<Action> {
    let brightness =
        |target, delta_pct| Action::Brightness(BrightnessAction::Step { target, delta_pct });
    Some(match key {
        "print" => screenshot(),
        "xf86display" => Action::CycleWorkspaceLayout,
        "xf86screensaver" => Action::LockSession,
        "xf86audioraisevolume" => Action::Audio(AudioAction::VolumeStep { delta_pct: 5 }),
        "xf86audiolowervolume" => Action::Audio(AudioAction::VolumeStep { delta_pct: -5 }),
        "xf86audiomute" => Action::Audio(AudioAction::ToggleMute),
        "xf86audiomicmute" => Action::Audio(AudioAction::ToggleMicMute),
        "xf86audioplay" => Action::Media(MediaAction::PlayPause),
        "xf86audiopause" => Action::Media(MediaAction::Pause),
        "xf86audionext" => Action::Media(MediaAction::Next),
        "xf86audioprev" => Action::Media(MediaAction::Previous),
        "xf86audiostop" => Action::Media(MediaAction::Stop),
        "xf86monbrightnessup" => brightness(BrightnessTarget::Display, 5),
        "xf86monbrightnessdown" => brightness(BrightnessTarget::Display, -5),
        "xf86kbdbrightnessup" => brightness(BrightnessTarget::Keyboard, 5),
        "xf86kbdbrightnessdown" => brightness(BrightnessTarget::Keyboard, -5),
        _ => return None,
    })
}

fn mod_key(chord: &KeyChord, ctx: &WorkflowContext) -> Option<Action> {
    let mods = chord.modifiers;
    if let Some(action) = resize_key(chord) {
        return Some(action);
    }
    if mods.ctrl {
        return ctrl_key(chord);
    }
    Some(match (mods.shift, chord.key.as_str()) {
        (true, "s") => screenshot(),
        (false, "return") => Action::Spawn {
            program: ctx.terminal.clone(),
            args: Vec::new(),
        },
        (false, "backspace") => Action::FocusNext,
        (true, "backspace") => Action::FocusPrev,
        (false, "v") => Action::ToggleFocusedFloating,
        (true, "f") => Action::ToggleFullscreen,
        (true, "return") => Action::SwapMaster,
        (false, "space") => Action::ToggleLauncher,
        (false, "grave") => Action::FocusWorkspacePrevious,
        (false, "prior" | "page_up" | "u") | (true, "tab") => Action::FocusWorkspaceDelta(-1),
        (false, "next" | "page_down" | "i" | "tab") => Action::FocusWorkspaceDelta(1),
        (false, "o") => Action::ToggleOverview,
        (true, "m") => Action::RestoreLastMinimized,
        (false, "s") => Action::StashFocused,
        (false, "escape") => Action::LockSession,
        (true, "e") => Action::Quit,
        (false, "g") if ctx.active_layout == DEFAULT_SCROLL_LAYOUT_ID => Action::LayoutCommand {
            command: "toggle_column_tabbed_display".to_owned(),
            args: Default::default(),
        },
        _ => return window_key(chord),
    })
}

fn ctrl_key(chord: &KeyChord) -> Option<Action> {
    if chord.modifiers.shift {
        return (chord.key == "h").then_some(Action::ToggleFocusedOutputHdr);
    }
    match chord.key.as_str() {
        "tab" => Some(Action::FocusWorkspacePrevious),
        "v" => Some(Action::SwitchFocusBetweenFloatingAndTiling),
        "h" => Some(Action::MoveDirection(Direction::Left)),
        "l" => Some(Action::MoveDirection(Direction::Right)),
        "j" => Some(Action::MoveDirection(Direction::Down)),
        "k" => Some(Action::MoveDirection(Direction::Up)),
        _ => None,
    }
}

fn resize_key(chord: &KeyChord) -> Option<Action> {
    let mods = chord.modifiers;
    let step = DEFAULT_RESIZE_STEP_PX as f32 * if mods.ctrl { 3.0 } else { 1.0 };
    let (dx, dy) = match (mods.shift, mods.ctrl, chord.key.as_str()) {
        (false, _, "minus") | (true, false, "h") => (-step, 0.0),
        (false, _, "equal") | (true, false, "l") => (step, 0.0),
        (true, _, "minus") | (true, false, "k") => (0.0, -step),
        (true, _, "equal") | (true, false, "j") => (0.0, step),
        _ => return None,
    };
    Some(Action::ResizeFocused { dx, dy })
}

fn direction(chord: &KeyChord) -> Option<Direction> {
    match chord.key.as_str() {
        "left" => Some(Direction::Left),
        "right" => Some(Direction::Right),
        "up" => Some(Direction::Up),
        "down" => Some(Direction::Down),
        _ => None,
    }
}

fn window_key(chord: &KeyChord) -> Option<Action> {
    if let Some(dir) = direction(chord) {
        return Some(if chord.modifiers.shift {
            Action::MoveDirection(dir)
        } else {
            Action::FocusDirection(dir)
        });
    }
    Some(match (chord.modifiers.shift, chord.key.as_str()) {
        (false, "w" | "q") => Action::CloseFocused,
        (false, "l") => Action::CycleWorkspaceLayout,
        (false, "t") => Action::ToggleFocusedFloating,
        (false, "f") => Action::ToggleFullscreen,
        (false, "comma") => Action::OpenSettings { page: None },
        (false, "h") => Action::ToggleHdrPopover,
        (true, "r") => Action::ToggleScreenRecording,
        _ => return workspace_key(chord),
    })
}

fn workspace_key(chord: &KeyChord) -> Option<Action> {
    let workspace = match chord.key.as_bytes() {
        [b'0'] => 10,
        [digit @ b'1'..=b'9'] => u32::from(digit - b'0'),
        _ => return None,
    };
    Some(if chord.modifiers.shift {
        Action::MoveFocusedToWorkspace(workspace)
    } else {
        Action::SwitchWorkspace(workspace)
    })
}
