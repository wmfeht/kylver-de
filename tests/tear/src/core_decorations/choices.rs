// SPDX-License-Identifier: MIT

use kylver_luau::decoration::{COMPACT_DECORATION_ID, LEFT_DECORATION_ID};
use kylver_tokens::DEFAULT_DECORATION_ID;
use tear_host::Choice;

use super::DecoAction;

pub(super) fn all() -> Vec<Choice<DecoAction>> {
    let mut out = vec![
        Choice::exact(DecoAction::AddRule {
            focused: Some(true),
            floating: None,
            fullscreen: None,
            tiled: Some(true),
            solo: None,
            app_pattern: Some("*foot*".to_owned()),
            title_pattern: None,
            workspace: Some(1),
            disable_titlebar: false,
            height: 36.0,
            overflow_buttons: false,
        }),
        Choice::exact(DecoAction::AddRule {
            focused: None,
            floating: Some(true),
            fullscreen: None,
            tiled: None,
            solo: Some(true),
            app_pattern: Some("org.example.*".to_owned()),
            title_pattern: Some("*Dialog*".to_owned()),
            workspace: None,
            disable_titlebar: true,
            height: 44.0,
            overflow_buttons: true,
        }),
        Choice::exact(DecoAction::SanitizeSet),
        Choice::exact(DecoAction::ResetSetToBuiltin),
        Choice::exact(DecoAction::EvaluateContext {
            focused: true,
            grabbed: false,
            drop_target: false,
            floating: true,
            fullscreen: false,
            urgent: true,
            xwayland: false,
            is_light: false,
            window_count: 2,
            workspace: 1,
            app_id: "org.example.app".to_owned(),
            title: "Dialog".to_owned(),
            in_overview: false,
            scale_pct: 125,
            with_tabs: true,
        }),
        Choice::exact(DecoAction::TestExtremeSanitize {
            use_nan: true,
            use_inf: false,
            overflow_buttons: true,
        }),
        Choice::exact(DecoAction::TestExtremeSanitize {
            use_nan: false,
            use_inf: true,
            overflow_buttons: false,
        }),
        Choice::exact(DecoAction::TestStringMatcher {
            pattern: "*".to_owned(),
            candidate: "anything".to_owned(),
        }),
        Choice::exact(DecoAction::TestFingerprintSensitivity),
        Choice::exact(DecoAction::RescanAndReload).weight(2),
    ];

    for pack in [
        DEFAULT_DECORATION_ID,
        COMPACT_DECORATION_ID,
        LEFT_DECORATION_ID,
        "compact",
        "left",
        "nonexistent",
    ] {
        out.push(Choice::exact(DecoAction::SwitchPack(pack.to_owned())));
        out.push(Choice::exact(DecoAction::SyncFromTheme(pack.to_owned())));
    }

    for corrupt in [false, true] {
        out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
            pack_id: "user.dyn".to_owned(),
            corrupt,
            height: 34,
        }));
    }
    out
}
