// SPDX-License-Identifier: MIT

use super::*;
use rune::KeyModifierState;

fn power_cases() -> [(PowerActionKind, SessionPowerAction, bool); 5] {
    [
        (PowerActionKind::Lock, SessionPowerAction::Lock, true),
        (PowerActionKind::Logout, SessionPowerAction::Logout, false),
        (PowerActionKind::Suspend, SessionPowerAction::Suspend, false),
        (PowerActionKind::Reboot, SessionPowerAction::Reboot, false),
        (
            PowerActionKind::Shutdown,
            SessionPowerAction::Shutdown,
            false,
        ),
    ]
}

#[test]
fn power_actions_emit_request_session_action_for_all_five_variants_without_subprocesses() {
    for (kind, session_action, expected_skip_confirm) in power_cases() {
        let mut state = fixture_state();
        state.on_show();
        assert!(state.visible);

        state.trigger_power_action(kind, None);

        assert!(!state.visible);
        let actions = state.take_actions();
        assert!(
            !actions.iter().any(|a| matches!(
                a,
                ShellAction::LaunchApp { program, .. }
                    if program == "systemctl" || program == "loginctl"
            )),
            "StartMenu must never spawn systemctl/loginctl for {kind:?}: {actions:?}"
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, ShellAction::Quit | ShellAction::QuitSession)),
            "StartMenu must never emit bare Quit/QuitSession for {kind:?}: {actions:?}"
        );
        assert_eq!(
            actions,
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: session_action,
                    skip_confirm: expected_skip_confirm,
                },
            ],
            "unexpected actions for {kind:?}"
        );
    }

    // Explicit skip_confirm = true bypasses confirmation for destructive actions.
    for (kind, session_action) in [
        (PowerActionKind::Logout, SessionPowerAction::Logout),
        (PowerActionKind::Suspend, SessionPowerAction::Suspend),
        (PowerActionKind::Reboot, SessionPowerAction::Reboot),
        (PowerActionKind::Shutdown, SessionPowerAction::Shutdown),
    ] {
        let mut state = fixture_state();
        state.on_show();
        state.trigger_power_action_with_confirm(kind, true, None);
        assert_eq!(
            state.take_actions(),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: session_action,
                    skip_confirm: true,
                },
            ]
        );
    }
}

fn show_power(menu: &mut MenuPanel) {
    let _ = menu.command("show", "power");
    let _ = menu.actions();
    menu.frame(0.0);
}

#[track_caller]
fn assert_request(menu: &MenuPanel, action: SessionPowerAction, skip_confirm: bool) {
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::HideLauncher,
            ShellAction::RequestSessionAction {
                action,
                skip_confirm
            },
        ]
    );
}

#[test]
fn power_route_shift_enter_bypasses_confirmation_and_plain_enter_confirms() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    show_power(&mut menu);
    let reboot_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "session.reboot")
        .expect("reboot item");

    menu.update(|s| s.browse_selected = reboot_idx);
    menu.press(Key::Enter);
    assert_request(&menu, SessionPowerAction::Reboot, false);

    // Re-open power route and press Shift+Enter -> skip_confirm: true.
    show_power(&mut menu);
    menu.update(|s| s.browse_selected = reboot_idx);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    menu.key(Key::Enter, shift);
    assert_request(&menu, SessionPowerAction::Reboot, true);

    // Shift-click on footer power button (Shut Down) bypasses confirmation end-to-end via
    // PanelDriver::on_modifiers -> Rune PhysicalInput::Modifiers -> tx.mods().shift.
    menu.show();
    menu.panel.on_modifiers(shift, KeyModifierState::default());
    let shutdown = menu.center("startmenu-power-4");
    menu.click_at(shutdown, FRAME);
    assert_request(&menu, SessionPowerAction::Shutdown, true);

    // Clearing Shift modifier restores default confirmation (skip_confirm: false).
    menu.show();
    menu.panel
        .on_modifiers(Mods::default(), KeyModifierState::default());
    menu.click_at(shutdown, FRAME);
    assert_request(&menu, SessionPowerAction::Shutdown, false);

    // Shift-click on a Browse power row (Reboot) also bypasses confirmation.
    show_power(&mut menu);
    let reboot = menu.center(&row_element_key(reboot_idx));
    menu.panel.on_modifiers(shift, KeyModifierState::default());
    menu.click_at(reboot, FRAME);
    assert_request(&menu, SessionPowerAction::Reboot, true);
}

#[test]
fn trigger_power_action_respects_confirm_power_actions_and_never_emits_quit() {
    // Lock skips confirmation even when confirmation is enabled for all other actions.
    for (kind, action, skip_confirm) in power_cases() {
        check_configured_request(kind, action, true, skip_confirm);
    }

    for (kind, action, _) in power_cases() {
        check_configured_request(kind, action, false, true);
    }
}

fn check_configured_request(
    kind: PowerActionKind,
    action: SessionPowerAction,
    confirm_power_actions: bool,
    skip_confirm: bool,
) {
    let mut state = StartMenuState::new(
        KylverLook::default(),
        fixture_launcher(),
        LauncherConfig {
            confirm_power_actions,
            ..LauncherConfig::default()
        },
    );
    state.on_show();
    state.trigger_power_action(kind, None);
    assert!(!state.visible);
    let actions = state.take_actions();
    assert!(!actions.iter().any(|a| matches!(a, ShellAction::Quit)));
    assert_eq!(
        actions,
        vec![
            ShellAction::HideLauncher,
            ShellAction::RequestSessionAction {
                action,
                skip_confirm
            },
        ],
        "{kind:?} with confirm_power_actions={confirm_power_actions}"
    );
}
