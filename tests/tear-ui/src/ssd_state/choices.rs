// SPDX-License-Identifier: MIT

use super::SsdAction;
use tear_host::Choice;

pub(super) fn windows() -> [Choice<SsdAction>; 4] {
    [
        Choice::exact(SsdAction::UpdateWindow {
            win_id: 1,
            focused: true,
            urgent: false,
            floating: false,
            maximized: false,
            fullscreen: false,
        })
        .weight(2),
        Choice::exact(SsdAction::UpdateWindow {
            win_id: 1,
            focused: false,
            urgent: true,
            floating: true,
            maximized: false,
            fullscreen: false,
        })
        .weight(2),
        Choice::exact(SsdAction::UpdateWindow {
            win_id: 2,
            focused: true,
            urgent: false,
            floating: false,
            maximized: true,
            fullscreen: false,
        }),
        Choice::exact(SsdAction::UpdateWindow {
            win_id: 2,
            focused: false,
            urgent: false,
            floating: false,
            maximized: false,
            fullscreen: true,
        }),
    ]
}

pub(super) fn continuous() -> [Choice<SsdAction>; 3] {
    [
        Choice::exact(SsdAction::SetCustomContinuous {
            win_id: 3,
            conic: true,
            dashed: false,
            pulse_glow: true,
            punch_out: true,
            enabled: true,
        }),
        Choice::exact(SsdAction::SetCustomContinuous {
            win_id: 3,
            conic: false,
            dashed: true,
            pulse_glow: false,
            punch_out: false,
            enabled: true,
        }),
        Choice::exact(SsdAction::SetCustomContinuous {
            win_id: 3,
            conic: false,
            dashed: false,
            pulse_glow: false,
            punch_out: true,
            enabled: false,
        }),
    ]
}

pub(super) fn engine() -> [Choice<SsdAction>; 12] {
    [
        Choice::exact(SsdAction::Tick {
            dt: 1.0 / 60.0,
            animations_enabled: true,
        })
        .weight(2),
        Choice::exact(SsdAction::Tick {
            dt: 0.0,
            animations_enabled: true,
        }),
        Choice::exact(SsdAction::Tick {
            dt: -1.0,
            animations_enabled: true,
        }),
        Choice::exact(SsdAction::Tick {
            dt: 10.0,
            animations_enabled: false,
        }),
        Choice::exact(SsdAction::SyncTheme {
            light: true,
            roundness: 0.0,
            animations_enabled: true,
            bump_rev: true,
        }),
        Choice::exact(SsdAction::SyncTheme {
            light: false,
            roundness: 2.0,
            animations_enabled: false,
            bump_rev: true,
        }),
        Choice::exact(SsdAction::SyncTheme {
            light: false,
            roundness: 1.0,
            animations_enabled: true,
            bump_rev: false,
        }),
        Choice::exact(SsdAction::PruneClosed { keep_ids: vec![1] }),
        Choice::exact(SsdAction::PruneClosed { keep_ids: vec![] }),
        Choice::exact(SsdAction::CompileWindow {
            win_id: 1,
            w: 800,
            h: 600,
            animations_enabled: true,
        }),
        Choice::exact(SsdAction::CompileWindow {
            win_id: 1,
            w: 0,
            h: 0,
            animations_enabled: true,
        }),
        Choice::exact(SsdAction::CompileWindow {
            win_id: 1,
            w: 20,
            h: 20,
            animations_enabled: true,
        }),
    ]
}

pub(super) fn tab_indicators() -> [Choice<SsdAction>; 4] {
    [
        Choice::exact(SsdAction::CheckTabIndicator {
            position: 0,
            within_column: false,
            tab_count: 3,
            w: 800,
            h: 600,
        }),
        Choice::exact(SsdAction::CheckTabIndicator {
            position: 1,
            within_column: true,
            tab_count: 8,
            w: 100,
            h: 40,
        })
        .weight(2),
        Choice::exact(SsdAction::CheckTabIndicator {
            position: 2,
            within_column: true,
            tab_count: 25,
            w: 16,
            h: 16,
        })
        .weight(2),
        Choice::exact(SsdAction::CheckTabIndicator {
            position: 3,
            within_column: false,
            tab_count: 0,
            w: 400,
            h: 300,
        }),
    ]
}

pub(super) fn hit_tests() -> [Choice<SsdAction>; 4] {
    [
        Choice::exact(SsdAction::CheckHitTest {
            style: 3,
            state: 0,
            floating: true,
            maximized: false,
            w: 400.0,
            h: 300.0,
            scale: 1.25,
            rotation_idx: 1,
            tab_count: 0,
        })
        .weight(2),
        Choice::exact(SsdAction::CheckHitTest {
            style: 3,
            state: 0,
            floating: true,
            maximized: false,
            w: 48.0,
            h: 80.0,
            scale: 1.0,
            rotation_idx: 0,
            tab_count: 0,
        })
        .weight(2),
        Choice::exact(SsdAction::CheckHitTest {
            style: 2,
            state: 1,
            floating: false,
            maximized: false,
            w: 120.0,
            h: 200.0,
            scale: 0.85,
            rotation_idx: 3,
            tab_count: 6,
        }),
        Choice::exact(SsdAction::CheckHitTest {
            style: 1,
            state: 2,
            floating: false,
            maximized: true,
            w: 300.0,
            h: 200.0,
            scale: 1.0,
            rotation_idx: 2,
            tab_count: 0,
        }),
    ]
}

pub(super) fn overview() -> [Choice<SsdAction>; 4] {
    [
        Choice::exact(SsdAction::CheckOverviewHud {
            query: "firefox".to_owned(),
            matched: 1,
            total: 4,
            ghost_count: 1,
            stash_count: 2,
            stash_only: false,
            stash_hovered: false,
            selected_action: Some(1),
            workspace: 2,
            max_width: 350,
        }),
        Choice::exact(SsdAction::CheckOverviewHud {
            query: "".to_owned(),
            matched: 0,
            total: 0,
            ghost_count: 0,
            stash_count: 3,
            stash_only: true,
            stash_hovered: true,
            selected_action: Some(2),
            workspace: 1,
            max_width: 100,
        }),
        Choice::exact(SsdAction::CheckOverviewHud {
            query: "term".to_owned(),
            matched: 0,
            total: 2,
            ghost_count: 2,
            stash_count: 0,
            stash_only: false,
            stash_hovered: true,
            selected_action: Some(0),
            workspace: 3,
            max_width: 560,
        }),
        Choice::exact(SsdAction::CheckOverviewHud {
            query: "".to_owned(),
            matched: 2,
            total: 2,
            ghost_count: 0,
            stash_count: 0,
            stash_only: false,
            stash_hovered: false,
            selected_action: None,
            workspace: 1,
            max_width: 900,
        }),
    ]
}

pub(super) fn chrome_reviews() -> Vec<Choice<SsdAction>> {
    let mut out = Vec::new();
    for (left_side, width, include_close, close_outermost, with_icon) in [
        (false, 36.0, true, false, false),
        (true, 36.0, true, false, false),
        (true, 36.0, true, false, true),
        (false, 36.0, true, true, false),
        (false, 36.0, false, false, false),
        (true, 64.0, true, false, false),
        (false, 200.0, true, false, false),
    ] {
        out.push(
            Choice::exact(SsdAction::CheckNarrowButtons {
                left_side,
                width,
                include_close,
                close_outermost,
                with_icon,
            })
            .weight(2),
        );
    }
    for (padding_x, draw_border, aligned_center, collapsed_buttons) in [
        (14.0, false, false, false),
        (14.0, true, false, false),
        (0.0, false, false, false),
        (24.0, false, true, false),
        (14.0, false, false, true),
        (14.0, true, false, true),
    ] {
        out.push(
            Choice::exact(SsdAction::CheckLeftEmptyTitlebar {
                padding_x,
                draw_border,
                aligned_center,
                collapsed_buttons,
            })
            .weight(2),
        );
    }
    for (button_side_left, padding_x, include_icon, floating) in [
        (false, 6.0, false, true),
        (false, 4.0, true, true),
        (true, 6.0, true, true),
        (false, 6.0, false, false),
    ] {
        out.push(
            Choice::exact(SsdAction::CheckBorderlessCompactButtons {
                button_side_left,
                padding_x,
                include_icon,
                floating,
            })
            .weight(2),
        );
    }
    for (titlebar_height, tab_style, compact_thickness, indicator_height) in [
        (30.0, 2, 0, 2.0),
        (41.0, 2, 5, 2.0),
        (56.0, 2, 99, 2.0),
        (64.0, 0, 5, 3.5),
        (56.0, 1, 5, 10.0),
    ] {
        out.push(
            Choice::exact(SsdAction::CheckActiveChromeSpec {
                titlebar_height,
                tab_style,
                compact_thickness,
                indicator_height,
            })
            .weight(2),
        );
    }
    for style in 0..4 {
        for explicit_bg in [false, true] {
            out.push(
                Choice::exact(SsdAction::CheckTabActiveBackground {
                    style,
                    explicit_bg,
                    active_first: style % 2 == 0,
                })
                .weight(2),
            );
        }
    }
    out
}
