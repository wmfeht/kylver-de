// SPDX-License-Identifier: MIT

use super::SettingsAction;
use tear_host::Choice;

pub(super) fn choices() -> Vec<Choice<SettingsAction>> {
    let mut out = navigation();
    out.extend(appearance());
    out.extend(shell());
    out.extend(keybinds());
    out.extend(preferences());
    out.extend(controls());
    out
}

fn navigation() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::NavigateTo(0)),
        Choice::exact(SettingsAction::NavigateTo(1)),
        Choice::exact(SettingsAction::NavigateTo(2)),
        Choice::exact(SettingsAction::NavigateTo(3)),
        Choice::exact(SettingsAction::NavigateTo(4)),
        Choice::exact(SettingsAction::NavigateTo(5)),
        Choice::exact(SettingsAction::NavigateTo(6)),
        Choice::exact(SettingsAction::NavigateTo(7)),
        Choice::exact(SettingsAction::OpenExtensionSettings(
            "kylver.audio".to_owned(),
        )),
        Choice::exact(SettingsAction::OpenExtensionSettings(
            "nonexistent.ext".to_owned(),
        )),
        Choice::exact(SettingsAction::SetWindowActive(false)),
        Choice::exact(SettingsAction::SetWindowActive(true)),
        Choice::exact(SettingsAction::SetSearchQuery("frosted".to_owned())),
        Choice::exact(SettingsAction::SetSearchQuery("discord".to_owned())),
        Choice::exact(SettingsAction::SetSearchQuery("".to_owned())),
    ]
}

fn appearance() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::SetThemeQuery("dark".to_owned())),
        Choice::exact(SettingsAction::SetThemeFilter(1)),
        Choice::exact(SettingsAction::SetThemeFilter(2)),
        Choice::exact(SettingsAction::SetThemePreset("kylver".to_owned())),
        Choice::exact(SettingsAction::SetThemePreset("kylver-light".to_owned())),
        Choice::exact(SettingsAction::SetThemePreset("kylver-dark".to_owned())),
        Choice::exact(SettingsAction::SetThemePreset("no-such-theme".to_owned())),
        Choice::exact(SettingsAction::PatchRoundness(0.0)),
        Choice::exact(SettingsAction::PatchRoundness(2.0)),
        Choice::exact(SettingsAction::PatchRoundness(99.0)),
        Choice::exact(SettingsAction::PatchRoundness(-5.0)),
        Choice::exact(SettingsAction::PatchTransparency {
            surface: 0.85,
            raised: 0.90,
            blur: 16.0,
            frosted: true,
            unfocused_mult: 1.2,
        }),
        Choice::exact(SettingsAction::PatchTransparency {
            surface: -0.5,
            raised: 5.0,
            blur: 999.0,
            frosted: true,
            unfocused_mult: -2.0,
        }),
        Choice::exact(SettingsAction::SetTransparencyEnabled(false)),
        Choice::exact(SettingsAction::SetTransparencyEnabled(true)),
        Choice::exact(SettingsAction::PatchBaseFontSize(14.0)),
        Choice::exact(SettingsAction::PatchBaseFontSize(0.0)),
        Choice::exact(SettingsAction::PatchBaseFontSize(100.0)),
        Choice::exact(SettingsAction::SetSansFont("IBM Plex Sans".to_owned())),
        Choice::exact(SettingsAction::SetMonoFont("Fira Code".to_owned())),
        Choice::exact(SettingsAction::PatchEffects {
            glow_blur: 24.0,
            shadow_blur: 32.0,
        }),
        Choice::exact(SettingsAction::PatchMotion(false)),
        Choice::exact(SettingsAction::PatchMotion(true)),
        Choice::exact(SettingsAction::ResetThemeOverrides),
        Choice::exact(SettingsAction::SetWallpaperFit(1)),
        Choice::exact(SettingsAction::ClearWallpaper),
        Choice::exact(SettingsAction::SetDecoration("kylver.neon".to_owned())),
    ]
}

fn shell() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::SetBarPosition(0)),
        Choice::exact(SettingsAction::SetBarPosition(2)),
        Choice::exact(SettingsAction::SetBarBackground(1)),
        Choice::exact(SettingsAction::SetBarVisible(false)),
        Choice::exact(SettingsAction::SetBarVisible(true)),
        Choice::exact(SettingsAction::AddWidgetToZone {
            zone: 0,
            widget_id: "custom.widget".to_owned(),
        })
        .weight(2),
        Choice::exact(SettingsAction::AddWidgetToZone {
            zone: 4,
            widget_id: "custom.widget".to_owned(),
        }),
        Choice::exact(SettingsAction::AddWidgetToZone {
            zone: 1,
            widget_id: "   ".to_owned(),
        }),
        Choice::exact(SettingsAction::RemoveWidgetFromZone {
            zone: 0,
            widget_id: "custom.widget".to_owned(),
        }),
        Choice::exact(SettingsAction::MoveWidgetInZone {
            zone: 4,
            widget_id: "kylver.audio".to_owned(),
            delta: -1,
        }),
        Choice::exact(SettingsAction::MoveWidgetToZone {
            widget_id: "kylver.audio".to_owned(),
            target: 0,
        })
        .weight(2),
        Choice::exact(SettingsAction::MoveWidgetToZone {
            widget_id: "kylver.audio".to_owned(),
            target: 4,
        }),
        Choice::exact(SettingsAction::SetLauncherLayout(true)),
        Choice::exact(SettingsAction::SetPinnedLayout(true)),
        Choice::exact(SettingsAction::UnpinLauncherItem("apps.firefox".to_owned())),
        Choice::exact(SettingsAction::SetDnd(true)),
        Choice::exact(SettingsAction::SetNotificationsConfig {
            timeout_ms: 0,
            max_visible: 999,
            muted: vec!["Discord".to_owned(), "Slack".to_owned()],
        }),
        Choice::exact(SettingsAction::RemoveMutedApp("discord".to_owned())),
    ]
}

fn keybinds() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::StartRecordingKeybind(
            "launcher.toggle".to_owned(),
        ))
        .weight(2),
        Choice::exact(SettingsAction::CancelRecordingKeybind),
        Choice::exact(SettingsAction::SetKeybind {
            id: "launcher.toggle".to_owned(),
            chord: "Mod+Shift+P".to_owned(),
        })
        .weight(2),
        Choice::exact(SettingsAction::SetKeybind {
            id: "window.close".to_owned(),
            chord: "Mod+Shift+P".to_owned(),
        })
        .weight(2),
        Choice::exact(SettingsAction::SetKeybind {
            id: "launcher.toggle".to_owned(),
            chord: "NotAValidChord!!!".to_owned(),
        }),
        Choice::exact(SettingsAction::ResetKeybind("launcher.toggle".to_owned())),
        Choice::exact(SettingsAction::SetResizeStepPx(-100)),
        Choice::exact(SettingsAction::SetResizeStepPx(9999)),
        Choice::exact(SettingsAction::ResetAllKeybinds),
    ]
}

fn preferences() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::SelectExtension("kylver.audio".to_owned())),
        Choice::exact(SettingsAction::ToggleTraceback("kylver.audio".to_owned())),
        Choice::exact(SettingsAction::SetExtensionEnabled {
            id: "kylver.audio".to_owned(),
            enabled: false,
        }),
        Choice::exact(SettingsAction::AddStringListItem {
            ext_id: "kylver.clock".to_owned(),
            key: "zones".to_owned(),
            item: "UTC".to_owned(),
        }),
        Choice::exact(SettingsAction::RemoveStringListItem {
            ext_id: "kylver.clock".to_owned(),
            key: "zones".to_owned(),
            index: 0,
        }),
        Choice::exact(SettingsAction::SetStayAwake(true)),
        Choice::exact(SettingsAction::SetScreensaverTimeout(99_999)),
        Choice::exact(SettingsAction::SetLockTimeout(99_999)),
        Choice::exact(SettingsAction::SetPreferredEditor(Some(
            "  nvim  ".to_owned(),
        ))),
        Choice::exact(SettingsAction::SetPreferredEditor(Some("   ".to_owned()))),
        Choice::exact(SettingsAction::ArmResetAll),
        Choice::exact(SettingsAction::CancelResetAll),
        Choice::exact(SettingsAction::ConfirmResetAll),
        Choice::exact(SettingsAction::ResetDefaults(Some("appearance".to_owned()))),
        Choice::exact(SettingsAction::ResetDefaults(Some("bar".to_owned()))),
        Choice::exact(SettingsAction::ResetDefaults(None)),
        Choice::exact(SettingsAction::ReloadAll),
    ]
}

fn controls() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::FocusSearchAndPoll),
        Choice::exact(SettingsAction::BlurRoundnessEdit("150%".to_owned())),
        Choice::exact(SettingsAction::BlurRoundnessEdit("-50".to_owned())),
        Choice::exact(SettingsAction::BlurRoundnessEdit("abc".to_owned())),
        Choice::exact(SettingsAction::BlurRoundnessEdit("999".to_owned())),
        Choice::exact(SettingsAction::StepNumberField(1)),
        Choice::exact(SettingsAction::StepNumberField(-5)),
        Choice::exact(SettingsAction::KeyEscape),
        Choice::exact(SettingsAction::KeyRecordChord {
            ch: 'k',
            logo: true,
            ctrl: false,
            shift: true,
        }),
        Choice::exact(SettingsAction::KeyRecordChord {
            ch: 'a',
            logo: false,
            ctrl: false,
            shift: false,
        }),
        Choice::exact(SettingsAction::FontPickerCheck {
            installed: vec![
                "Inter".to_owned(),
                "inter".to_owned(),
                "  ".to_owned(),
                "Bad\nFont".to_owned(),
                "Fira Code".to_owned(),
            ],
            custom: Some("Custom Sans".to_owned()),
            query: "custom".to_owned(),
        }),
        Choice::exact(SettingsAction::FontPickerCheck {
            installed: vec!["JetBrains Mono".to_owned(), "Arial".to_owned()],
            custom: Some("arial".to_owned()),
            query: "".to_owned(),
        }),
    ]
}
