// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn key_chord_parses_mod_aliases_and_normalizes_keys() {
    let enter = KeyChord::parse("Mod+Enter").expect("parse Mod+Enter");
    assert!(enter.modifiers.mod_key);
    assert!(!enter.modifiers.shift);
    assert_eq!(enter.key, "return");

    let close = KeyChord::parse("Mod+W").expect("parse Mod+W");
    assert!(close.modifiers.mod_key);
    assert_eq!(close.key, "w");
    assert_eq!(KeyChord::parse("Super+W").expect("parse Super+W"), close);
    assert!(KeyChord::parse("Alt+W").is_err());

    let resize = KeyChord::parse("Mod+Shift+Left").expect("parse Mod+Shift+Left");
    assert!(resize.modifiers.mod_key && resize.modifiers.shift);
    assert_eq!(resize.key, "left");
}

#[test]
fn key_chord_normalizes_xf86_hardware_keysyms_and_aliases() {
    let cases = [
        ("XF86AudioRaiseVolume", "xf86audioraisevolume"),
        ("VolumeUp", "xf86audioraisevolume"),
        ("volumeup", "xf86audioraisevolume"),
        ("XF86AudioLowerVolume", "xf86audiolowervolume"),
        ("VolumeDown", "xf86audiolowervolume"),
        ("XF86AudioMute", "xf86audiomute"),
        ("Mute", "xf86audiomute"),
        ("XF86AudioMicMute", "xf86audiomicmute"),
        ("MicMute", "xf86audiomicmute"),
        ("XF86AudioPlay", "xf86audioplay"),
        ("XF86AudioPause", "xf86audiopause"),
        ("XF86AudioNext", "xf86audionext"),
        ("XF86AudioPrev", "xf86audioprev"),
        ("XF86AudioStop", "xf86audiostop"),
        ("XF86MonBrightnessUp", "xf86monbrightnessup"),
        ("XF86MonBrightnessDown", "xf86monbrightnessdown"),
        ("XF86KbdBrightnessUp", "xf86kbdbrightnessup"),
        ("XF86KbdBrightnessDown", "xf86kbdbrightnessdown"),
        ("XF86ScreenSaver", "xf86screensaver"),
        ("XF86Sleep", "xf86sleep"),
        ("XF86PowerOff", "xf86poweroff"),
    ];

    for (raw, expected) in cases {
        let parsed =
            KeyChord::parse(raw).unwrap_or_else(|err| panic!("failed to parse `{raw}`: {err}"));
        assert_eq!(parsed.key, expected, "unexpected canonical key for `{raw}`");
        assert_eq!(parsed.modifiers, KeyModifiers::default());
    }

    // Alias chords must compare equal to their canonical XKB names.
    for (alias, canonical) in [
        ("VolumeUp", "XF86AudioRaiseVolume"),
        ("VolumeDown", "XF86AudioLowerVolume"),
        ("Mute", "XF86AudioMute"),
        ("MicMute", "XF86AudioMicMute"),
    ] {
        assert_eq!(
            KeyChord::parse(alias),
            KeyChord::parse(canonical),
            "{alias}"
        );
    }
    // Pause key remains distinct from XF86AudioPause.
    assert_eq!(KeyChord::parse("Pause").expect("Pause").key, "pause");
}

#[test]
fn hardware_actions_forward_audio_media_and_brightness() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    for audio in [
        AudioAction::VolumeStep { delta_pct: 5 },
        AudioAction::ToggleMute,
        AudioAction::ToggleMicMute,
    ] {
        assert_eq!(
            reduce(&mut state, Action::Audio(audio)),
            [Effect::Audio(audio)]
        );
    }
    assert_eq!(
        reduce(&mut state, Action::Media(MediaAction::PlayPause)),
        vec![Effect::Media(MediaAction::PlayPause)]
    );
    for (target, delta_pct) in [
        (BrightnessTarget::Display, 5),
        (BrightnessTarget::Keyboard, -10),
    ] {
        let step = BrightnessAction::Step { target, delta_pct };
        assert_eq!(
            reduce(&mut state, Action::Brightness(step)),
            [Effect::Brightness(step)]
        );
    }
}

#[test]
fn shell_actions_forward_until_session_lock() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    for (action, effect) in [
        (
            Action::Notifications(NotificationAction::ToggleDnd),
            Effect::Notifications(NotificationAction::ToggleDnd),
        ),
        (Action::ToggleBar, Effect::ToggleBar),
        (Action::OpenPowerMenu, Effect::OpenPowerMenu),
    ] {
        assert_eq!(reduce(&mut state, action), [effect]);
    }
    assert_eq!(
        reduce(
            &mut state,
            Action::OpenShellModal {
                modal_id: "kylver.clipboard".to_owned(),
                args_json: Some(r#"{"mode":"history"}"#.to_owned()),
            }
        ),
        vec![Effect::OpenShellModal {
            modal_id: "kylver.clipboard".to_owned(),
            args_json: Some(r#"{"mode":"history"}"#.to_owned()),
        }]
    );

    // Engage session lock.
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());

    // Shell modals, bar toggle, power menu, and notifications are strictly blocked while locked.
    for action in [
        Action::ToggleBar,
        Action::OpenPowerMenu,
        Action::OpenShellModal {
            modal_id: "kylver.clipboard".to_owned(),
            args_json: None,
        },
        Action::Notifications(NotificationAction::ToggleDnd),
        Action::Notifications(NotificationAction::DismissLatest),
    ] {
        assert!(reduce(&mut state, action).is_empty());
    }
}

#[test]
fn hardware_actions_remain_available_to_locked_reducer() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());
    // Hardware audio/media/brightness actions remain permitted by the pure reducer
    // (compositor-level [lockscreen] policy gates them in WP-07-1).
    assert_eq!(
        reduce(&mut state, Action::Audio(AudioAction::ToggleMute)),
        vec![Effect::Audio(AudioAction::ToggleMute)]
    );
    assert_eq!(
        reduce(&mut state, Action::Media(MediaAction::Next)),
        vec![Effect::Media(MediaAction::Next)]
    );
    assert_eq!(
        reduce(
            &mut state,
            Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: -5,
            })
        ),
        vec![Effect::Brightness(BrightnessAction::Step {
            target: BrightnessTarget::Display,
            delta_pct: -5,
        })]
    );
}

#[test]
fn spawn_and_quit_forward_process_effects() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let spawn_effects = reduce(
        &mut state,
        Action::Spawn {
            program: "foot".to_owned(),
            args: Vec::new(),
        },
    );
    assert_eq!(
        spawn_effects,
        vec![Effect::SpawnProcess {
            program: "foot".to_owned(),
            args: Vec::new(),
        }]
    );

    let quit_effects = reduce(&mut state, Action::Quit);
    assert_eq!(quit_effects, vec![Effect::QuitCompositor]);
}
