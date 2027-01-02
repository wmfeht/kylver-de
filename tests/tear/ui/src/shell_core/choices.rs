// SPDX-License-Identifier: MIT

use super::ShellCoreAction;
use kylver_shell_core::{FOCUS_PRIME_DURATION, TOOLTIP_INITIAL_DELAY, TOOLTIP_WATCHDOG_INTERVAL};
use tear_host::Choice;

pub(super) fn cutouts() -> [Choice<ShellCoreAction>; 6] {
    [
        Choice::exact(ShellCoreAction::CutoutInsert {
            connector: "eDP-1".to_owned(),
            height: 36.0,
            edge: 0,
            floor: None,
        }),
        Choice::exact(ShellCoreAction::CutoutInsert {
            connector: "*".to_owned(),
            height: 28.0,
            edge: 0,
            floor: Some(32.0),
        }),
        Choice::exact(ShellCoreAction::CutoutQuery {
            connector: "eDP-1".to_owned(),
            bar_edge: 0,
            bar_size: 30.0,
        }),
        Choice::exact(ShellCoreAction::CutoutQuery {
            connector: "DP-99".to_owned(),
            bar_edge: 0,
            bar_size: -10.0,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::CutoutFromJson(
            r#"{"cutouts":[{"output":"eDP-1","height":38}]}"#.to_owned(),
        )),
        Choice::exact(ShellCoreAction::CutoutFromJson("invalid".to_owned())),
    ]
}

pub(super) fn tooltips() -> [Choice<ShellCoreAction>; 14] {
    [
        Choice::exact(ShellCoreAction::TooltipEnter {
            owner_id: "ws-1".to_owned(),
            text: "Workspace 1".to_owned(),
            is_panel: false,
            edge: 0,
            mon_gid: Some(1),
        })
        .weight(2),
        Choice::exact(ShellCoreAction::TooltipEnter {
            owner_id: "ws-2".to_owned(),
            text: "Workspace 2".to_owned(),
            is_panel: false,
            edge: 0,
            mon_gid: Some(1),
        })
        .weight(2),
        Choice::exact(ShellCoreAction::TooltipEnter {
            owner_id: "ws-3".to_owned(),
            text: "   ".to_owned(),
            is_panel: false,
            edge: 0,
            mon_gid: Some(1),
        }),
        Choice::exact(ShellCoreAction::TooltipHeartbeat("ws-1".to_owned())),
        Choice::exact(ShellCoreAction::TooltipLeave("ws-1".to_owned())),
        Choice::exact(ShellCoreAction::TooltipLeave("ws-2".to_owned())),
        Choice::exact(ShellCoreAction::TooltipTick(
            TOOLTIP_INITIAL_DELAY.as_millis() as u64,
        ))
        .weight(2),
        Choice::exact(ShellCoreAction::TooltipTick(150)),
        Choice::exact(ShellCoreAction::TooltipWatchdog {
            advance_ms: TOOLTIP_WATCHDOG_INTERVAL.as_millis() as u64,
            hover_alive: true,
        }),
        Choice::exact(ShellCoreAction::TooltipWatchdog {
            advance_ms: 50,
            hover_alive: false,
        }),
        Choice::exact(ShellCoreAction::TooltipSyncText {
            owner_id: "ws-1".to_owned(),
            new_text: "Updated 1".to_owned(),
            is_panel: false,
            mon_gid: Some(1),
        }),
        Choice::exact(ShellCoreAction::TooltipSyncText {
            owner_id: "ws-1".to_owned(),
            new_text: "  ".to_owned(),
            is_panel: false,
            mon_gid: Some(1),
        }),
        Choice::exact(ShellCoreAction::TooltipDismiss {
            preserve_warm: true,
        }),
        Choice::exact(ShellCoreAction::TooltipDismiss {
            preserve_warm: false,
        }),
    ]
}

pub(super) fn popups() -> [Choice<ShellCoreAction>; 16] {
    [
        Choice::exact(ShellCoreAction::RegisterBarTarget {
            owner_id: "network".to_owned(),
            section: 4,
            order: 0,
            x: 1700.0,
            has_panel: true,
            mon_gid: Some(1),
        })
        .weight(2),
        Choice::exact(ShellCoreAction::RegisterBarTarget {
            owner_id: "audio".to_owned(),
            section: 4,
            order: 1,
            x: 1750.0,
            has_panel: true,
            mon_gid: Some(1),
        })
        .weight(2),
        Choice::exact(ShellCoreAction::RegisterBarTarget {
            owner_id: "clock".to_owned(),
            section: 2,
            order: 0,
            x: 900.0,
            has_panel: true,
            mon_gid: Some(2),
        }),
        Choice::exact(ShellCoreAction::ClearBarTargets(Some(1))),
        Choice::exact(ShellCoreAction::RequestPopupCard {
            owner_id: "network".to_owned(),
            section: 4,
            mon_gid: Some(1),
            toggle_if_same: true,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::RequestKeyboardPanel {
            owner_id: "audio".to_owned(),
            section: 4,
            mon_gid: Some(1),
            prime_ms: FOCUS_PRIME_DURATION.as_millis() as u64,
            toggle_if_same: true,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::AdvanceFocusPrime(40)),
        Choice::exact(ShellCoreAction::AdvanceFocusPrime(100)),
        Choice::exact(ShellCoreAction::BackdropClick { x: 1710.0, y: 12.0 }),
        Choice::exact(ShellCoreAction::BackdropClick {
            x: 1650.0,
            y: 100.0,
        }),
        Choice::exact(ShellCoreAction::BackdropClick { x: 100.0, y: 500.0 }),
        Choice::exact(ShellCoreAction::CyclePanel(true)),
        Choice::exact(ShellCoreAction::CyclePanel(false)),
        Choice::exact(ShellCoreAction::DismissPopout),
        Choice::exact(ShellCoreAction::DismissIfOwner("audio".to_owned())),
        Choice::exact(ShellCoreAction::DismissForMonitor(1)),
    ]
}

pub(super) fn geometry() -> [Choice<ShellCoreAction>; 7] {
    [
        Choice::exact(ShellCoreAction::CheckPlacement {
            edge: 0,
            thickness: 32.0,
            fx: 12.0,
            fy: 8.0,
            floating: true,
            mon_w: 1920.0,
            mon_h: 1080.0,
        }),
        Choice::exact(ShellCoreAction::CheckPlacement {
            edge: 0,
            thickness: 40.0,
            fx: 100.0,
            fy: 500.0,
            floating: true,
            mon_w: 800.0,
            mon_h: 400.0,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::CheckPlacement {
            edge: 2,
            thickness: 40.0,
            fx: 500.0,
            fy: 20.0,
            floating: true,
            mon_w: 400.0,
            mon_h: 600.0,
        }),
        Choice::exact(ShellCoreAction::CheckPlacement {
            edge: 1,
            thickness: 30.25,
            fx: 16.0,
            fy: 7.25,
            floating: true,
            mon_w: 1920.0,
            mon_h: 1080.0,
        }),
        Choice::exact(ShellCoreAction::CheckPlacement {
            edge: 3,
            thickness: 32.0,
            fx: 18.0,
            fy: 6.0,
            floating: true,
            mon_w: 1440.0,
            mon_h: 900.0,
        }),
        Choice::exact(ShellCoreAction::CheckTooltipRect {
            is_panel: false,
            edge: 0,
            ax: 10.0,
            ay: 0.0,
            mon_w: 800.0,
            mon_h: 600.0,
        }),
        Choice::exact(ShellCoreAction::CheckTooltipRect {
            is_panel: true,
            edge: 1,
            ax: 780.0,
            ay: 590.0,
            mon_w: 800.0,
            mon_h: 600.0,
        }),
    ]
}

pub(super) fn panel() -> [Choice<ShellCoreAction>; 5] {
    [
        Choice::exact(ShellCoreAction::PanelSetViewport {
            w: 400.0,
            h: 300.0,
            scale: 1.5,
        }),
        Choice::exact(ShellCoreAction::PanelSetViewport {
            w: -10.0,
            h: 0.0,
            scale: -1.0,
        }),
        Choice::exact(ShellCoreAction::PanelStepFrame {
            dt: 0.016,
            ack_done: true,
        }),
        Choice::exact(ShellCoreAction::PanelStepFrame {
            dt: -1.0,
            ack_done: false,
        }),
        Choice::exact(ShellCoreAction::PanelForceResync),
    ]
}

pub(super) fn luau_popouts() -> [Choice<ShellCoreAction>; 9] {
    [
        Choice::exact(ShellCoreAction::RequestLuauPopout {
            owner_id: "kylver.audio".to_owned(),
            content_panel_id: Some("mixer".to_owned()),
            section: 4,
            mon_gid: Some(1),
            toggle_if_same: true,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::RequestLuauPopout {
            owner_id: "kylver.audio".to_owned(),
            content_panel_id: Some("   ".to_owned()),
            section: 4,
            mon_gid: Some(1),
            toggle_if_same: true,
        }),
        Choice::exact(ShellCoreAction::RequestLuauPopout {
            owner_id: "kylver.audio".to_owned(),
            content_panel_id: Some("kylver.audio".to_owned()),
            section: 4,
            mon_gid: Some(2),
            toggle_if_same: false,
        }),
        Choice::exact(ShellCoreAction::ReplacePopoutWithReturn {
            owner_id: "kylver.network".to_owned(),
            content_panel_id: Some("wifi-detail".to_owned()),
            section: 4,
            mon_gid: Some(1),
        }),
        Choice::exact(ShellCoreAction::PopReturnPopout),
        Choice::exact(ShellCoreAction::DismissIfOwnerOrContent {
            ext_id: "kylver.audio".to_owned(),
            panel_id: Some("mixer".to_owned()),
        }),
        Choice::exact(ShellCoreAction::RefreshLuauPanel {
            output_gid: Some(0),
            output_name: "".to_owned(),
            mon_w: 1920.0,
            mon_h: 1080.0,
            scale: 1.0,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::RefreshLuauPanel {
            output_gid: Some(2),
            output_name: "DP-2".to_owned(),
            mon_w: 2560.0,
            mon_h: 1440.0,
            scale: 1.5,
        })
        .weight(2),
        Choice::exact(ShellCoreAction::RefreshLuauPanel {
            output_gid: None,
            output_name: "DP-1".to_owned(),
            mon_w: 1920.0,
            mon_h: 1080.0,
            scale: 1.0,
        }),
    ]
}

pub(super) fn modals() -> [Choice<ShellCoreAction>; 7] {
    [
        Choice::exact(ShellCoreAction::OpenModal {
            ext_id: "kylver.polkit".to_owned(),
            target_window_id: Some(42),
            monitor: Some("DP-1".to_owned()),
        }),
        Choice::exact(ShellCoreAction::OpenModal {
            ext_id: "kylver.portal-picker".to_owned(),
            target_window_id: None,
            monitor: None,
        }),
        Choice::exact(ShellCoreAction::OpenModal {
            ext_id: "kylver.clipboard".to_owned(),
            target_window_id: Some(7),
            monitor: Some("DP-2".to_owned()),
        }),
        Choice::exact(ShellCoreAction::CloseModalIfExt("kylver.polkit".to_owned())),
        Choice::exact(ShellCoreAction::ClearModal),
        Choice::exact(ShellCoreAction::CheckModalXkbLayout {
            active_short: "   ".to_owned(),
            active_index: 1,
            layouts: vec![(0, "US".to_owned()), (1, "DE".to_owned())],
        }),
        Choice::exact(ShellCoreAction::CheckModalXkbLayout {
            active_short: "".to_owned(),
            active_index: 99,
            layouts: vec![(0, "  ".to_owned())],
        }),
    ]
}

pub(super) fn session_lock() -> [Choice<ShellCoreAction>; 18] {
    [
        Choice::exact(ShellCoreAction::LockSetPam(false)),
        Choice::exact(ShellCoreAction::LockSetPam(true)),
        Choice::exact(ShellCoreAction::LockRequest).weight(2),
        Choice::exact(ShellCoreAction::LockCompositorLocked).weight(2),
        Choice::exact(ShellCoreAction::LockCompositorFinished),
        Choice::exact(ShellCoreAction::LockSurfaceCommitted(1)),
        Choice::exact(ShellCoreAction::LockOutputRemoved(1)),
        Choice::exact(ShellCoreAction::LockOutputFocused(1)),
        Choice::exact(ShellCoreAction::LockClearOutputs),
        Choice::exact(ShellCoreAction::LockTypeChar('a')).weight(2),
        Choice::exact(ShellCoreAction::LockTypeChar('\0')),
        Choice::exact(ShellCoreAction::LockBackspace),
        Choice::exact(ShellCoreAction::LockClear),
        Choice::exact(ShellCoreAction::LockSubmit).weight(2),
        Choice::exact(ShellCoreAction::LockPamResult(0)),
        Choice::exact(ShellCoreAction::LockPamResult(1)),
        Choice::exact(ShellCoreAction::LockRuntimeError("lock lost".to_owned())),
        Choice::exact(ShellCoreAction::LockWake),
    ]
}
