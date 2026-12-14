//! Built-in bindings for sessions without a loaded workflow.

use super::WorkflowContext;
use kylver_core::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, KeyChord, KeyModifiers, MediaAction,
};

pub(super) fn fallback_keybind(chord: &KeyChord, ctx: &WorkflowContext) -> Option<Vec<Action>> {
    let modifiers = chord.modifiers;
    let action = if modifiers == KeyModifiers::default() {
        hardware_key(&chord.key)
    } else if modifiers.mod_key && !modifiers.ctrl {
        mod_key(&chord.key, modifiers.shift, ctx)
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

fn mod_key(key: &str, shift: bool, ctx: &WorkflowContext) -> Option<Action> {
    Some(match (shift, key) {
        (true, "s") => screenshot(),
        (true, "r") => Action::ToggleScreenRecording,
        (false, "w") => Action::CloseFocused,
        (false, "return") => Action::Spawn {
            program: ctx.terminal.clone(),
            args: Vec::new(),
        },
        (false, "left") | (true, "h") => Action::ResizeFocused { dx: -64.0, dy: 0.0 },
        (false, "right") | (true, "l") => Action::ResizeFocused { dx: 64.0, dy: 0.0 },
        (false, "up") | (true, "k") => Action::ResizeFocused { dx: 0.0, dy: -64.0 },
        (false, "down") | (true, "j") => Action::ResizeFocused { dx: 0.0, dy: 64.0 },
        (false, "tab") => Action::FocusNext,
        (true, "tab") => Action::FocusPrev,
        (false, "f") => Action::ToggleFocusedFloating,
        (true, "return") => Action::SwapMaster,
        (false, "space") => Action::ToggleLauncher,
        (false, "comma") => Action::OpenSettings { page: None },
        (false, "o") => Action::ToggleOverview,
        (false, "s") => Action::StashFocused,
        (false, "escape") => Action::LockSession,
        (true, "e") => Action::Quit,
        _ => return workspace_key(key, shift),
    })
}

fn workspace_key(key: &str, shift: bool) -> Option<Action> {
    let workspace = match key.as_bytes() {
        [b'0'] => 10,
        [digit @ b'1'..=b'9'] => u32::from(digit - b'0'),
        _ => return None,
    };
    Some(if shift {
        Action::MoveFocusedToWorkspace(workspace)
    } else {
        Action::SwitchWorkspace(workspace)
    })
}
