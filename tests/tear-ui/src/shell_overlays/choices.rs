// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::OverlayAction;

pub(super) fn all() -> Vec<Choice<OverlayAction>> {
    let mut out = clipboard();
    out.extend(emoji());
    out.extend(osd());
    out.extend(hdr_popover());
    out.extend(theme_picker());
    out
}

fn clipboard() -> Vec<Choice<OverlayAction>> {
    vec![
        Choice::exact(OverlayAction::ClipOpen(String::new())).weight(2),
        Choice::exact(OverlayAction::ClipOpen("cargo".to_owned())),
        Choice::exact(OverlayAction::ClipClose),
        Choice::exact(OverlayAction::ClipSyncEntries(0)).weight(2),
        Choice::exact(OverlayAction::ClipSyncEntries(1)).weight(2),
        Choice::exact(OverlayAction::ClipSyncEntries(2)),
        Choice::exact(OverlayAction::ClipSyncEntries(3)),
        Choice::exact(OverlayAction::ClipSyncConfig {
            max_visible: 0,
            decode_max_px: 0,
        }),
        Choice::exact(OverlayAction::ClipSyncConfig {
            max_visible: 500,
            decode_max_px: 2048,
        }),
        Choice::exact(OverlayAction::ClipNavigate(1)),
        Choice::exact(OverlayAction::ClipNavigate(-1)),
        Choice::exact(OverlayAction::ClipNavigate(2)),
        Choice::exact(OverlayAction::ClipType("hello".to_owned())),
        Choice::exact(OverlayAction::ClipBackspace),
        Choice::exact(OverlayAction::ClipActivate),
        Choice::exact(OverlayAction::ClipTogglePin(None)),
        Choice::exact(OverlayAction::ClipDelete(Some("c2".to_owned()))),
        Choice::exact(OverlayAction::ClipTriggerClear(false)).weight(2),
        Choice::exact(OverlayAction::ClipTriggerClear(true)),
        Choice::exact(OverlayAction::ClipFireTimer { stale_offset: 0 }),
        Choice::exact(OverlayAction::ClipFireTimer { stale_offset: 1 }),
        Choice::exact(OverlayAction::ClipEscape),
        Choice::exact(OverlayAction::ClipConfirm),
        Choice::exact(OverlayAction::ClipPasteSucceeded),
        Choice::exact(OverlayAction::ClipPinUpdated {
            id: "c2".to_owned(),
            pinned: true,
        }),
        Choice::exact(OverlayAction::ClipEntryDeleted("c1".to_owned())),
        Choice::exact(OverlayAction::ClipHistoryCleared(false)),
        Choice::exact(OverlayAction::ClipHistoryCleared(true)),
        Choice::exact(OverlayAction::ClipActionFailed("wl-copy failed".to_owned())),
    ]
}

fn emoji() -> Vec<Choice<OverlayAction>> {
    vec![
        Choice::exact(OverlayAction::EmojiOpen {
            query: String::new(),
            category: "All".to_owned(),
            page_rows: 5,
        })
        .weight(2),
        Choice::exact(OverlayAction::EmojiOpen {
            query: "smile".to_owned(),
            category: "Recent".to_owned(),
            page_rows: 0,
        }),
        Choice::exact(OverlayAction::EmojiClose),
        Choice::exact(OverlayAction::EmojiSyncConfig {
            columns: 0,
            max_recents: 2,
        }),
        Choice::exact(OverlayAction::EmojiSyncConfig {
            columns: 20,
            max_recents: 100,
        }),
        Choice::exact(OverlayAction::EmojiCycleCategory(1)),
        Choice::exact(OverlayAction::EmojiCycleCategory(-1)),
        Choice::exact(OverlayAction::EmojiSelectCategory("Recent".to_owned())),
        Choice::exact(OverlayAction::EmojiSelectCategory("Nonexistent".to_owned())),
        Choice::exact(OverlayAction::EmojiType("fire".to_owned())),
        Choice::exact(OverlayAction::EmojiBackspace),
        Choice::exact(OverlayAction::EmojiWheel(1)),
        Choice::exact(OverlayAction::EmojiSetPageRows(0)),
        Choice::exact(OverlayAction::EmojiConfirm),
        Choice::exact(OverlayAction::EmojiCopySucceeded("🔥".to_owned())).weight(2),
        Choice::exact(OverlayAction::EmojiCopySucceeded("🚀".to_owned())),
        Choice::exact(OverlayAction::EmojiCopyFailed("clipboard busy".to_owned())),
        Choice::exact(OverlayAction::EmojiEscape),
    ]
}

fn osd() -> Vec<Choice<OverlayAction>> {
    vec![
        Choice::exact(OverlayAction::OsdSyncSnapshot {
            pw_available: true,
            volume_pct: 65,
            muted: false,
            backlight_available: true,
            backlight_pct: 80,
            night_light_on: true,
            kelvin: 4200,
            caps_lock: false,
            show_volume: true,
            reduce_motion: false,
            dt_ms: 100,
        })
        .weight(2),
        Choice::exact(OverlayAction::OsdSyncSnapshot {
            pw_available: true,
            volume_pct: 180,
            muted: true,
            backlight_available: true,
            backlight_pct: 0,
            night_light_on: true,
            kelvin: 500,
            caps_lock: true,
            show_volume: true,
            reduce_motion: true,
            dt_ms: 250,
        })
        .weight(2),
        Choice::exact(OverlayAction::OsdSyncSnapshot {
            pw_available: false,
            volume_pct: 0,
            muted: false,
            backlight_available: false,
            backlight_pct: 0,
            night_light_on: false,
            kelvin: 6500,
            caps_lock: false,
            show_volume: false,
            reduce_motion: false,
            dt_ms: 50,
        }),
        Choice::exact(OverlayAction::OsdShow {
            icon: "volume-muted".to_owned(),
            percent: Some(200),
            timeout_ms: Some(1500),
        }),
        Choice::exact(OverlayAction::OsdIdentify {
            output: "DP-1".to_owned(),
            number: 1,
            timeout_ms: Some(2000),
        }),
        Choice::exact(OverlayAction::OsdClearIdentify),
        Choice::exact(OverlayAction::OsdHide(false)),
        Choice::exact(OverlayAction::OsdHide(true)),
        Choice::exact(OverlayAction::OsdTick(500)),
        Choice::exact(OverlayAction::OsdTick(5000)),
        Choice::exact(OverlayAction::OsdTick(-200)),
    ]
}

fn hdr_popover() -> Vec<Choice<OverlayAction>> {
    vec![
        Choice::exact(OverlayAction::HdrOpen {
            window_id: Some(101),
            output: "DP-1".to_owned(),
        })
        .weight(2),
        Choice::exact(OverlayAction::HdrOpen {
            window_id: None,
            output: "DP-1".to_owned(),
        }),
        Choice::exact(OverlayAction::HdrSnapshot(0)).weight(2),
        Choice::exact(OverlayAction::HdrSnapshot(1)),
        Choice::exact(OverlayAction::HdrSnapshot(2)),
        Choice::exact(OverlayAction::HdrSnapshot(3)),
        Choice::exact(OverlayAction::HdrRevertPending {
            output: "DP-1".to_owned(),
            secs: 15,
            error: None,
        }),
        Choice::exact(OverlayAction::HdrRevertPending {
            output: "DP-1".to_owned(),
            secs: 0,
            error: None,
        }),
        Choice::exact(OverlayAction::HdrRevertPending {
            output: "HDMI-A-1".to_owned(),
            secs: 0,
            error: Some("revert failed".to_owned()),
        }),
        Choice::exact(OverlayAction::HdrContext {
            light: true,
            transparent: false,
        }),
        Choice::exact(OverlayAction::HdrContext {
            light: false,
            transparent: true,
        }),
        Choice::exact(OverlayAction::HdrSetVisible(true)).weight(2),
        Choice::exact(OverlayAction::HdrSetVisible(false)),
        Choice::exact(OverlayAction::HdrKey(0)),
        Choice::exact(OverlayAction::HdrKey(3)),
        Choice::exact(OverlayAction::HdrKey(4)),
        Choice::exact(OverlayAction::HdrKey(5)),
        Choice::exact(OverlayAction::HdrStepFrame).weight(2),
    ]
}

fn theme_picker() -> Vec<Choice<OverlayAction>> {
    vec![
        Choice::exact(OverlayAction::ThemeOpen {
            filter: String::new(),
        }),
        Choice::exact(OverlayAction::ThemeOpen {
            filter: "dark".to_owned(),
        })
        .weight(2),
        Choice::exact(OverlayAction::ThemeOpen {
            filter: "dark\nline\r\ntwo".to_owned(),
        })
        .weight(2),
        Choice::exact(OverlayAction::ThemeOpen {
            filter:
                "supercalifragilistic-long-theme-filter-query-exceeding-hero-card-width-1234567890"
                    .to_owned(),
        })
        .weight(2),
        Choice::exact(OverlayAction::ThemeType("a\nb".to_owned())),
        Choice::exact(OverlayAction::ThemeType("light".to_owned())),
        Choice::exact(OverlayAction::ThemeBackspace),
        Choice::exact(OverlayAction::ThemeClearFilter),
        Choice::exact(OverlayAction::ThemeEscape),
        Choice::exact(OverlayAction::ThemeStep(1)),
        Choice::exact(OverlayAction::ThemeClose),
        Choice::exact(OverlayAction::ThemeSetViewport {
            width: 1440.0,
            height: 900.0,
            font_scale: 1.0,
            preset_idx: 0,
            roundness: Some(1.0),
        }),
        Choice::exact(OverlayAction::ThemeSetViewport {
            width: 1280.0,
            height: 720.0,
            font_scale: 1.25,
            preset_idx: 1,
            roundness: Some(0.0),
        }),
        Choice::exact(OverlayAction::ThemeSetViewport {
            width: 640.0,
            height: 400.0,
            font_scale: 1.5,
            preset_idx: 2,
            roundness: None,
        }),
        Choice::exact(OverlayAction::ThemeSetViewport {
            width: 480.0,
            height: 320.0,
            font_scale: 2.0,
            preset_idx: 3,
            roundness: Some(1.0),
        }),
        Choice::exact(OverlayAction::ThemeSetViewport {
            width: 360.0,
            height: 280.0,
            font_scale: 2.0,
            preset_idx: 4,
            roundness: Some(0.0),
        }),
    ]
}
