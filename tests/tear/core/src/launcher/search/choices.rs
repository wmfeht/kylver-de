// SPDX-License-Identifier: MIT

use super::{LauncherAction, recent, search};
use kylver_tear_support::composite::Choice;

pub(super) fn all() -> Vec<Choice<LauncherAction>> {
    let mut out = mutations();
    routes(&mut out);
    search::choices(&mut out);
    commands(&mut out);
    recent::choices(&mut out);
    out
}

fn mutations() -> Vec<Choice<LauncherAction>> {
    vec![
        Choice::exact(LauncherAction::AddApp {
            desktop_id: "firefox".to_owned(),
            name: "Firefox".to_owned(),
            keywords: vec!["browser".to_owned(), "web".to_owned()],
            exec: "firefox --new-window %u".to_owned(),
            terminal: false,
        }),
        Choice::exact(LauncherAction::AddApp {
            desktop_id: "org.kde.kate".to_owned(),
            name: "Kate Editor".to_owned(),
            keywords: vec!["text".to_owned(), "code".to_owned()],
            exec: "kate -b %U".to_owned(),
            terminal: false,
        }),
        Choice::exact(LauncherAction::AddApp {
            desktop_id: "btop".to_owned(),
            name: "btop++".to_owned(),
            keywords: vec!["monitor".to_owned()],
            exec: "btop".to_owned(),
            terminal: true,
        }),
        Choice::exact(LauncherAction::RemoveApp("firefox".to_owned())),
        Choice::exact(LauncherAction::SetPresets(vec![
            "kylver-dark".to_owned(),
            "tokyo-night".to_owned(),
            "nord".to_owned(),
        ])),
        Choice::exact(LauncherAction::SetPresets(vec![
            "my_custom_theme".to_owned(),
            "theme.v2".to_owned(),
            "UPPER_CASE".to_owned(),
        ])),
        Choice::exact(LauncherAction::AddWindow {
            id: 1,
            app_id: "firefox".to_owned(),
            title: "Firefox Release Notes".to_owned(),
            workspace_id: 2,
            focused: true,
        }),
        Choice::exact(LauncherAction::AddWindow {
            id: 2,
            app_id: "foot".to_owned(),
            title: "   ".to_owned(),
            workspace_id: 1,
            focused: false,
        }),
        Choice::exact(LauncherAction::ClearWindows),
        Choice::exact(LauncherAction::PinItem("apps.foot".to_owned())).weight(2),
        Choice::exact(LauncherAction::PinItem("apps.firefox".to_owned())).weight(2),
        Choice::exact(LauncherAction::PinItem("session.lock".to_owned())),
        Choice::exact(LauncherAction::PinItem("settings".to_owned())),
        Choice::exact(LauncherAction::PinItem("appearance".to_owned())),
        Choice::exact(LauncherAction::UnpinItem("settings".to_owned())),
        Choice::exact(LauncherAction::UnpinItem("apps.foot".to_owned())),
        Choice::exact(LauncherAction::ToggleShowOpenWindows),
    ]
}

fn routes(out: &mut Vec<Choice<LauncherAction>>) {
    for route in [
        "",
        "   ",
        "root",
        "apps",
        "windows",
        "recent",
        "themes",
        "power",
        "appearance",
        "appearance.themes",
        "appearance.themes.tokyo-night",
        "appearance.themes.my_custom_theme",
        "appearance.themes.theme.v2",
        "appearance.wallpapers",
        "wallpapers",
        "style.themes",
        "power.reboot",
        "session.lock",
        "lock-screen",
        "apps.foot",
        "apps.firefox",
        "\"appearance.themes\"",
        r#"{"route":"power.reboot"}"#,
        r#"{"menu":"recent"}"#,
        r#"{"mode":"themes"}"#,
        r#"{"other":"ignored"}"#,
        "{not valid json",
        "unknown.deep.path",
        "...",
        "POWER_MENU",
    ] {
        out.push(Choice::exact(LauncherAction::ResolveRouteCheck(
            route.to_owned(),
        )));
    }
}

fn commands(out: &mut Vec<Choice<LauncherAction>>) {
    for (raw_exec, terminal) in [
        ("firefox --new-window %u %%", false),
        (
            r#"env "FOO=bar baz" /usr/bin/app --title 'My App' "%F""#,
            false,
        ),
        ("btop --utf-force", true),
        (r#"sh -c 'echo "100%%" %u'"#, false),
        (r#"app "a\"b" 'c\d' e\ f"#, false),
        ("   ", false),
        (r#""""#, false),
        ("%u %F", false),
        (r#"app "unclosed quote"#, false),
        (r#"app "trailing\\" %f"#, false),
    ] {
        out.push(Choice::exact(LauncherAction::ExecParseCheck {
            raw_exec: raw_exec.to_owned(),
            terminal,
        }));
    }
}
