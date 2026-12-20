// SPDX-License-Identifier: MIT

use super::DecoAction;
use kylver_luau::decoration::{MINIMAL_DECORATION_ID, NEON_DECORATION_ID};
use kylver_tokens::DEFAULT_DECORATION_ID;
use tear_host::Choice;

pub(super) fn all() -> Vec<Choice<DecoAction>> {
    let mut out = rule_choices();
    add_contexts(&mut out);
    add_edge_cases(&mut out);
    add_packs(&mut out);
    out
}

fn rule_choices() -> Vec<Choice<DecoAction>> {
    vec![
        Choice::exact(DecoAction::AddRule {
            focused: Some(true),
            floating: None,
            fullscreen: None,
            tiled: Some(true),
            solo: None,
            app_pattern: Some("*foot*".to_owned()),
            title_pattern: None,
            workspace: Some(1),
            disable: false,
            border_width: 4.0,
            overflow_layers: false,
        }),
        Choice::exact(DecoAction::AddRule {
            focused: None,
            floating: Some(true),
            fullscreen: None,
            tiled: None,
            solo: Some(true),
            app_pattern: None,
            title_pattern: Some("Settings*".to_owned()),
            workspace: None,
            disable: false,
            border_width: 999.0,
            overflow_layers: true,
        }),
        Choice::exact(DecoAction::AddRule {
            focused: None,
            floating: None,
            fullscreen: Some(true),
            tiled: None,
            solo: None,
            app_pattern: None,
            title_pattern: None,
            workspace: None,
            disable: true,
            border_width: -5.0,
            overflow_layers: false,
        }),
        Choice::exact(DecoAction::SanitizeSet).weight(2),
        Choice::exact(DecoAction::ResetSetToBuiltin),
    ]
}

fn add_contexts(out: &mut Vec<Choice<DecoAction>>) {
    for (focused, floating, fullscreen, urgent, wc, app, title, tabs) in [
        (false, false, false, false, 1, "foot", "Terminal", false),
        (
            true,
            false,
            false,
            false,
            2,
            "org.mozilla.firefox",
            "GitHub",
            true,
        ),
        (
            true,
            true,
            false,
            true,
            1,
            "kylver-settings",
            "Settings - Appearance",
            false,
        ),
        (true, false, true, false, 3, "mpv", "Video", false),
    ] {
        out.push(Choice::exact(DecoAction::EvaluateContext {
            focused,
            grabbed: floating && urgent,
            drop_target: !focused && !floating,
            floating,
            fullscreen,
            urgent,
            xwayland: wc > 2,
            is_light: wc % 2 == 0,
            window_count: wc,
            workspace: 1,
            app_id: app.to_owned(),
            title: title.to_owned(),
            in_overview: wc == 2,
            scale_pct: if wc == 2 { 52 } else { 100 },
            with_tabs: tabs,
        }));
    }
}

fn add_edge_cases(out: &mut Vec<Choice<DecoAction>>) {
    for (use_nan, use_inf, angle, stops, min_op, max_op) in [
        (true, false, 45.0, 0, 0.8, 0.2),
        (false, true, -725.0, 1, -0.5, 2.5),
        (false, false, 1080.5, 12, 0.9, 0.1),
        (false, false, -30.0, 3, 0.2, 0.6),
    ] {
        out.push(Choice::exact(DecoAction::TestExtremeSanitize {
            use_nan,
            use_inf,
            angle_deg: angle,
            stop_count: stops,
            min_op,
            max_op,
        }));
    }

    for (pat, cand) in [
        ("firefox", "Firefox"),
        ("org.kde.*", "org.kde.dolphin"),
        ("*ghostty*", "com.mitchellh.ghostty"),
        ("***a***b***", "xxAyyBzz"),
        ("*", ""),
        ("", ""),
        ("", "nonempty"),
        ("foo*bar", "foobar"),
        ("foo*bar", "foobaz"),
        ("*übung*", "Übung"),
    ] {
        out.push(Choice::exact(DecoAction::TestStringMatcher {
            pattern: pat.to_owned(),
            candidate: cand.to_owned(),
        }));
    }

    out.push(Choice::exact(DecoAction::TestFingerprintSensitivity).weight(2));
}

fn add_packs(out: &mut Vec<Choice<DecoAction>>) {
    for pack in [
        DEFAULT_DECORATION_ID,
        NEON_DECORATION_ID,
        MINIMAL_DECORATION_ID,
        "neon",
        "minimal",
        "default",
        "user.dyn",
        "nonexistent",
    ] {
        out.push(Choice::exact(DecoAction::SwitchPack(pack.to_owned())));
        out.push(Choice::exact(DecoAction::SyncFromTheme(pack.to_owned())));
    }

    out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
        pack_id: "user.dyn".to_owned(),
        corrupt: false,
        width_base: 2,
    }));
    out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
        pack_id: "user.dyn".to_owned(),
        corrupt: true,
        width_base: 2,
    }));
    out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
        pack_id: DEFAULT_DECORATION_ID.to_owned(),
        corrupt: false,
        width_base: 5,
    }));
    out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
        pack_id: DEFAULT_DECORATION_ID.to_owned(),
        corrupt: true,
        width_base: 5,
    }));
    out.push(Choice::exact(DecoAction::RescanAndReload).weight(2));
    out.push(Choice::exact(DecoAction::BumpThemeRevision));
    out.push(Choice::exact(DecoAction::TestDynamicMemoization).weight(2));
}
