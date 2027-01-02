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
    out.extend(audio_routing());
    out.extend(displays_and_hdr());
    out.extend(desktop_widgets());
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
            enabled: Some(true),
            surface: 0.85,
            raised: 0.90,
            blur: 16.0,
            frosted: true,
            unfocused_mult: 1.2,
        }),
        Choice::exact(SettingsAction::PatchTransparency {
            enabled: Some(false),
            surface: 1.0,
            raised: 1.0,
            blur: 0.0,
            frosted: false,
            unfocused_mult: 1.0,
        }),
        Choice::exact(SettingsAction::PatchTransparency {
            enabled: None,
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
        Choice::exact(SettingsAction::SetDecoration("kylver.left".to_owned())),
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

fn audio_routing() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::AudioLoadFixture(0)).weight(2),
        Choice::exact(SettingsAction::AudioLoadFixture(1)),
        Choice::exact(SettingsAction::AudioLoadFixture(2)),
        Choice::exact(SettingsAction::AudioLoadFixture(3)),
        Choice::exact(SettingsAction::AudioBumpGeneration),
        Choice::exact(SettingsAction::AudioDropEndpoint {
            drop_stream: Some(61),
            drop_sink: None,
        }),
        Choice::exact(SettingsAction::AudioDropEndpoint {
            drop_stream: None,
            drop_sink: Some(42),
        }),
        Choice::exact(SettingsAction::AudioMoveStream {
            stream_id: 61,
            target_device_id: 42,
            record: false,
        })
        .weight(2),
        Choice::exact(SettingsAction::AudioMoveStream {
            stream_id: 63,
            target_device_id: 41,
            record: false,
        }),
        Choice::exact(SettingsAction::AudioMoveStream {
            stream_id: 71,
            target_device_id: 52,
            record: true,
        }),
        Choice::exact(SettingsAction::AudioUndoMove),
        Choice::exact(SettingsAction::AudioSetDeferMove(true)),
        Choice::exact(SettingsAction::AudioSetDeferMove(false)),
        Choice::exact(SettingsAction::AudioSetFailNextMove(true)),
        Choice::exact(SettingsAction::AudioSetFailNextRemember(true)),
        Choice::exact(SettingsAction::AudioRetryRemember),
        Choice::exact(SettingsAction::AudioSelectView(0)),
        Choice::exact(SettingsAction::AudioSelectView(1)),
        Choice::exact(SettingsAction::AudioVolumeMutePoll {
            flip_order: false,
            muted: true,
        }),
        Choice::exact(SettingsAction::AudioVolumeMutePoll {
            flip_order: true,
            muted: false,
        }),
        Choice::exact(SettingsAction::AudioNavigateRefreshesBeforeSeed),
        Choice::exact(SettingsAction::AudioEmptyNameWildcardRejected),
        Choice::exact(SettingsAction::AudioDeviceSocketKeyRestriction { single_sink: false }),
        Choice::exact(SettingsAction::AudioDeviceSocketKeyRestriction { single_sink: true }),
        Choice::exact(SettingsAction::AudioSourceUnplugMidDrag),
        Choice::exact(SettingsAction::AppShortcutRecorderAndUnmodifiedKeys),
        Choice::exact(SettingsAction::AppShortcutRevokePersistedOnly { fail_persist: true }),
        Choice::exact(SettingsAction::AppShortcutRevokePersistedOnly {
            fail_persist: false,
        }),
        Choice::exact(SettingsAction::KeybindsChangedFilterActiveHotkeys { with_active: true }),
        Choice::exact(SettingsAction::KeybindsChangedFilterActiveHotkeys { with_active: false }),
    ]
}

fn displays_and_hdr() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::DisplaySelect("eDP-1".to_owned())),
        Choice::exact(SettingsAction::DisplaySelect("DP-1".to_owned())).weight(2),
        Choice::exact(SettingsAction::DisplaySelect("HDMI-A-1".to_owned())).weight(2),
        Choice::exact(SettingsAction::DisplayMutateExternal {
            drop_dp1: true,
            add_hdmi: true,
            toggle_hdr: true,
            revert_secs: Some(12),
        })
        .weight(2),
        Choice::exact(SettingsAction::DisplayMutateExternal {
            drop_dp1: false,
            add_hdmi: false,
            toggle_hdr: true,
            revert_secs: None,
        })
        .weight(2),
        Choice::exact(SettingsAction::DisplayEditAndApply {
            scale_120: 150,
            hdr_enabled: true,
            apply: false,
        })
        .weight(2),
        Choice::exact(SettingsAction::DisplayEditAndApply {
            scale_120: 120,
            hdr_enabled: false,
            apply: true,
        }),
        Choice::exact(SettingsAction::DisplayKeepChanges),
        Choice::exact(SettingsAction::DisplayRevertChanges),
        Choice::exact(SettingsAction::DisplayIdentify("DP-1".to_owned())),
        Choice::exact(SettingsAction::DisplayIdentify("HDMI-A-1".to_owned())),
        Choice::exact(SettingsAction::DisplayBrightness {
            backlight: 150,
            push_async_err: true,
            held: true,
        }),
        Choice::exact(SettingsAction::DisplayBrightness {
            backlight: 40,
            push_async_err: false,
            held: false,
        }),
        Choice::exact(SettingsAction::HdrStartCalibration {
            output: "DP-1".to_owned(),
            hdr_enabled: true,
        }),
        Choice::exact(SettingsAction::HdrCancelCalibration),
        Choice::exact(SettingsAction::HdrRefresh),
    ]
}

fn desktop_widgets() -> Vec<Choice<SettingsAction>> {
    vec![
        Choice::exact(SettingsAction::DwSeedFixture).weight(3),
        Choice::exact(SettingsAction::DwToggleCatalog),
        Choice::exact(SettingsAction::DwTogglePermissions).weight(2),
        Choice::exact(SettingsAction::DwSetPauseAnimations(true)),
        Choice::exact(SettingsAction::DwSetPauseAnimations(false)),
        Choice::exact(SettingsAction::DwAddWidget("kylver.tide".to_owned())),
        Choice::exact(SettingsAction::DwAddWidget(
            "kylver.desktop-motif".to_owned(),
        )),
        Choice::exact(SettingsAction::DwSetEnabled {
            id: "tide-1".to_owned(),
            enabled: false,
        }),
        Choice::exact(SettingsAction::DwSetEnabled {
            id: "tide-1".to_owned(),
            enabled: true,
        }),
        Choice::exact(SettingsAction::DwRemoveWidget("tide-1".to_owned())),
        Choice::exact(SettingsAction::DwMoveToOutput("tide-1".to_owned())),
        Choice::exact(SettingsAction::DwRetryWidget("monitor-1".to_owned())),
        Choice::exact(SettingsAction::DwSetPermission {
            placement_id: "monitor-1".to_owned(),
            rule_id: "system.cpu".to_owned(),
            action: 0,
        })
        .weight(2),
        Choice::exact(SettingsAction::DwSetPermission {
            placement_id: "monitor-1".to_owned(),
            rule_id: "system.cpu".to_owned(),
            action: 1,
        }),
        Choice::exact(SettingsAction::DwSetPermission {
            placement_id: "monitor-1".to_owned(),
            rule_id: "system.cpu".to_owned(),
            action: 2,
        })
        .weight(2),
        Choice::exact(SettingsAction::DwImportDivergenceAndClear).weight(2),
        Choice::exact(SettingsAction::DwInvalidPluginIds),
        Choice::exact(SettingsAction::DwSearchRoutes),
    ]
}
