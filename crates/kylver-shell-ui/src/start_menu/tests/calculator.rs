// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::{LauncherActionKind, MenuKind};

fn ctrl_mods() -> Mods {
    Mods {
        ctrl: true,
        ..Mods::default()
    }
}

fn open_with_query(query: &str) -> MenuPanel {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text(query);
    menu
}

#[test]
fn exact_base_conversions_around_two_to_53_display_and_copy_exact_payloads() {
    let cases = [
        ("9007199254740991", "0x1FFFFFFFFFFFFF"),
        ("9007199254740992", "0x20000000000000"),
        ("9007199254740993", "0x20000000000001"),
        ("-9007199254740991", "-0x1FFFFFFFFFFFFF"),
        ("-9007199254740992", "-0x20000000000000"),
        ("-9007199254740993", "-0x20000000000001"),
    ];

    for (dec, hex) in cases {
        let mut menu = open_with_query(&format!("{dec} to hex"));
        let row = &menu.state().search_rows[0].row;
        assert_eq!(row.kind, MenuKind::Calculator);
        assert_eq!(row.label, hex, "{dec} to hex label");
        assert!(
            row.path.contains(&format!("DEC {dec}")),
            "expected exact DEC {dec} in path, got {}",
            row.path
        );

        menu.shortcut("c", ctrl_mods());
        assert_eq!(
            menu.actions(),
            vec![ShellAction::CopyToClipboard {
                text: hex.to_owned(),
                feedback: format!("Copied {hex}"),
            }],
            "{dec} to hex Ctrl+C payload"
        );
        assert!(menu.state().visible, "Ctrl+C must keep launcher open");

        menu.press(Key::Enter);
        assert_eq!(
            menu.actions(),
            vec![
                ShellAction::CopyToClipboard {
                    text: hex.to_owned(),
                    feedback: format!("Copied {hex}"),
                },
                ShellAction::HideLauncher,
            ],
            "{dec} to hex Enter payload"
        );
        assert!(!menu.state().visible, "Enter must close launcher");
    }
}

#[test]
fn invalid_math_and_imprecise_base_conversion_show_error_and_disable_copy() {
    let cases = [
        ("=1/0", "Cannot divide by zero"),
        (
            "9007199254740993.0 to hex",
            "Exact integer unavailable for base conversion",
        ),
        ("2^63 to hex", "Value out of 64-bit integer range"),
        ("=2 +", "Incomplete expression"),
    ];

    for (query, expected_message) in cases {
        let mut menu = open_with_query(query);
        let first = &menu.state().search_rows[0];
        assert_eq!(first.section, SearchSection::Calculator);
        assert_eq!(first.row.item_id, "calc.error");
        assert_eq!(first.row.label, expected_message, "{query}");
        assert_eq!(first.row.action_kind, LauncherActionKind::None);

        menu.shortcut("c", ctrl_mods());
        assert!(
            menu.actions().is_empty(),
            "Ctrl+C must not copy calculator error for {query}"
        );
        assert!(menu.state().visible);

        menu.press(Key::Enter);
        assert!(
            menu.actions().is_empty(),
            "Enter must not copy or close on calculator error for {query}"
        );
        assert!(menu.state().visible);
    }

    let mut menu = open_with_query("=2 +");
    assert_eq!(
        menu.state().search_rows[0].row.label,
        "Incomplete expression"
    );
    menu.type_text(" 3");
    assert_eq!(menu.state().search_rows[0].row.label, "5");
    menu.shortcut("c", ctrl_mods());
    assert_eq!(
        menu.actions(),
        vec![ShellAction::CopyToClipboard {
            text: "5".to_owned(),
            feedback: "Copied 5".to_owned(),
        }]
    );

    let miss_menu = open_with_query("zzznomatchapp");
    assert!(miss_menu.state().search_rows.is_empty());
}

#[test]
fn cpu_panel_runtime_renders_calculator_error_card_without_copy_pill() {
    let mut menu = open_with_query("=1/0");
    menu.frame(0.0);
    assert_eq!(menu.state().search_rows[0].row.item_id, "calc.error");
    assert_eq!(
        menu.state().search_rows[0].row.label,
        "Cannot divide by zero"
    );

    let layout = menu.panel.cpu_runtime().runtime();
    assert!(layout.find(&row_element_key(0)).is_some());
    assert!(
        layout.find("startmenu-calc-copy-pill-0").is_none(),
        "calculator error card must not show Enter-to-copy pill"
    );
    let elements = layout.elements();
    let footer_title = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("startmenu-footer-title"))
        .and_then(|el| el.text.as_deref());
    let footer_hint = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("startmenu-footer-hint"))
        .and_then(|el| el.text.as_deref().or(el.label.as_deref()));
    assert_eq!(footer_title, Some("Edit expression"));
    assert_eq!(footer_hint, Some("Esc Clear"));
}
