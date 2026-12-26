// SPDX-License-Identifier: MIT

use kylver_services::launcher::{AppColorPreset, AppOverride};

use super::customize::new_menu;
use super::*;

fn commit_from_name_field(menu: &mut MenuPanel) -> Vec<ShellAction> {
    menu.frame(0.0);
    let _ = menu.actions();
    menu.click(CUSTOMIZE_NAME_FIELD_KEY, FRAME);
    menu.press(Key::Enter);
    menu.actions()
}

fn assert_single_set_override(actions: Vec<ShellAction>, name: &str, color: Option<&str>) {
    assert_eq!(
        actions,
        vec![ShellAction::SetAppOverride {
            desktop_id: "strata".to_owned(),
            override_value: AppOverride {
                display_name: Some(name.to_owned()),
                icon: None,
                color: color.map(str::to_owned),
            },
            generation: 1,
        }]
    );
}

#[test]
fn enter_in_name_field_preserves_color_when_custom_color_panel_untouched() {
    let cases = [
        (Some(AppColorPreset::Blue), "Projects", Some("blue")),
        (None, "Workspace", None),
    ];
    for (preset, name, expected_color) in cases {
        let mut menu = new_menu();
        menu.update(|s| {
            assert!(s.open_customize_for_app("apps.strata", None));
            let d = s.customize.as_mut().expect("dialog open");
            d.display_name = rune::TextEdit::new(name);
            if preset.is_some() {
                d.select_preset_color(preset);
            }
            d.open_custom_color();
        });
        assert_single_set_override(commit_from_name_field(&mut menu), name, expected_color);
    }
}

#[test]
fn enter_in_name_field_commits_without_picking_emoji_when_picker_open() {
    let mut menu = new_menu();
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("dialog open");
        d.display_name = rune::TextEdit::new("Notes");
        d.toggle_emoji_picker();
        d.emoji_query = rune::TextEdit::new("rocket");
    });
    assert_single_set_override(commit_from_name_field(&mut menu), "Notes", None);
}

#[test]
fn customize_command_focuses_name_field_and_isolates_typing_from_query() {
    let mut menu = new_menu();
    menu.frame(0.0);
    let reply = menu.command("customize", "apps.strata");
    assert_eq!(reply["opened"], true);
    menu.frame(FRAME);
    assert_eq!(
        menu.panel.cpu_runtime().runtime().presented_focus_key(),
        Some(CUSTOMIZE_NAME_FIELD_KEY)
    );

    menu.type_text("Projects");
    menu.frame(FRAME);
    assert_eq!(menu.state().query.text, "");
    assert_eq!(
        menu.state()
            .customize
            .as_ref()
            .expect("dialog open")
            .display_name
            .text,
        "Projects"
    );
}

fn assert_customize_focus(menu: &MenuPanel, step: usize, direction: &str) {
    let background_keys = [QUERY_FIELD_KEY, ALL_APPS_BUTTON_KEY, EDIT_PINS_BUTTON_KEY];
    let focused = menu.panel.cpu_runtime().runtime().presented_focus_key();
    assert!(
        focused.is_some_and(|k| !background_keys.contains(&k) && k.starts_with("startmenu-customize-")),
        "{direction} step {step} escaped customize dialog to {focused:?}"
    );
}

#[test]
fn customize_dialog_traps_tab_focus_away_from_background_launcher() {
    let mut menu = new_menu();
    menu.frame(0.0);
    let reply = menu.command("customize", "apps.strata");
    assert_eq!(reply["opened"], true);
    menu.frame(FRAME);

    let mut seen_done = false;
    let mut seen_cancel = false;
    for step in 0..80 {
        assert_customize_focus(&menu, step, "Tab");
        let focused = menu.panel.cpu_runtime().runtime().presented_focus_key();
        seen_done |= focused == Some(CUSTOMIZE_DONE_BUTTON_KEY);
        seen_cancel |= focused == Some(CUSTOMIZE_CANCEL_BUTTON_KEY);
        menu.press(Key::Tab);
        menu.frame(FRAME);
    }
    assert!(
        seen_done && seen_cancel,
        "Tab cycle must visit dialog footer buttons"
    );

    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    for step in 0..80 {
        menu.key(Key::Tab, shift);
        menu.frame(FRAME);
        assert_customize_focus(&menu, step, "Shift+Tab");
    }

    menu.type_text("xyz");
    assert_eq!(menu.state().query.text, "");

    menu.press(Key::Escape);
    menu.frame(FRAME);
    assert!(!menu.state().is_customize_open());
    assert_eq!(
        menu.panel.cpu_runtime().runtime().presented_focus_key(),
        Some(QUERY_FIELD_KEY)
    );
}
