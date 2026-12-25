// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{POWER_CONFIRM_SETTING_KEY, ServiceHub};
use kylver_shell_core::SurfaceContext;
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

fn destructive_item_cases() -> [(&'static str, &'static str, SessionPowerAction, &'static str); 4] {
    [
        (
            "session.suspend",
            "suspend",
            SessionPowerAction::Suspend,
            "startmenu-power-1",
        ),
        (
            "session.logout",
            "log out",
            SessionPowerAction::Logout,
            "startmenu-power-2",
        ),
        (
            "session.reboot",
            "reboot",
            SessionPowerAction::Reboot,
            "startmenu-power-3",
        ),
        (
            "session.shutdown",
            "shut down",
            SessionPowerAction::Shutdown,
            "startmenu-power-4",
        ),
    ]
}

fn shift_mods() -> Mods {
    Mods {
        shift: true,
        ..Mods::default()
    }
}

fn key_repeat(menu: &mut MenuPanel, key: Key, mods: Mods) {
    menu.panel
        .on_key(KeyEvent { key, mods }, true, true, &menu.dispatcher);
    menu.frame(FRAME);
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
}

fn show_power(menu: &mut MenuPanel) {
    let _ = menu.command("show", "power");
    let _ = menu.actions();
    menu.frame(0.0);
}

fn select_search_item(menu: &mut MenuPanel, query: &str, item_id: &str) {
    menu.show();
    menu.command("show", "");
    let _ = menu.actions();
    menu.type_text(query);
    let idx = menu
        .state()
        .search_rows
        .iter()
        .position(|entry| entry.row.item_id == item_id)
        .unwrap_or_else(|| panic!("expected search row `{item_id}` for `{query}`"));
    menu.update(|s| s.search_selected = idx);
}

fn select_power_item(menu: &mut MenuPanel, item_id: &str) -> usize {
    show_power(menu);
    let idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == item_id)
        .unwrap_or_else(|| panic!("expected browse row `{item_id}`"));
    menu.update(|s| s.browse_selected = idx);
    idx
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
fn power_route_shift_enter_and_shift_click_honor_confirmation_policy() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    let shift = shift_mods();

    for (item_id, query, session_action, footer_key) in destructive_item_cases() {
        // Search: Enter and Shift+Enter both require confirmation.
        select_search_item(&mut menu, query, item_id);
        menu.press(Key::Enter);
        assert_request(&menu, session_action, false);

        select_search_item(&mut menu, query, item_id);
        menu.key(Key::Enter, shift);
        assert_request(&menu, session_action, false);

        // Repeat Enter does not dispatch any action.
        select_search_item(&mut menu, query, item_id);
        key_repeat(&mut menu, Key::Enter, Mods::default());
        assert!(menu.actions().is_empty());

        // Session list: Enter, Shift+Enter, and Shift-click all require confirmation.
        let idx = select_power_item(&mut menu, item_id);
        menu.press(Key::Enter);
        assert_request(&menu, session_action, false);

        select_power_item(&mut menu, item_id);
        menu.key(Key::Enter, shift);
        assert_request(&menu, session_action, false);

        select_power_item(&mut menu, item_id);
        let row_pos = menu.center(&row_element_key(idx));
        menu.panel.on_modifiers(shift, KeyModifierState::default());
        menu.click_at(row_pos, FRAME);
        assert_request(&menu, session_action, false);

        // Footer: Shift-click and plain click both require confirmation.
        menu.show();
        let footer_pos = menu.center(footer_key);
        menu.panel.on_modifiers(shift, KeyModifierState::default());
        menu.click_at(footer_pos, FRAME);
        assert_request(&menu, session_action, false);

        menu.show();
        menu.panel
            .on_modifiers(Mods::default(), KeyModifierState::default());
        menu.click_at(footer_pos, FRAME);
        assert_request(&menu, session_action, false);
    }

    // Lock stays immediate from search, Session list, and footer.
    select_search_item(&mut menu, "lock", "session.lock");
    menu.key(Key::Enter, shift);
    assert_request(&menu, SessionPowerAction::Lock, true);

    menu.show();
    let lock_pos = menu.center("startmenu-power-0");
    menu.click_at(lock_pos, FRAME);
    assert_request(&menu, SessionPowerAction::Lock, true);
}

#[test]
fn power_actions_skip_confirmation_only_when_policy_disables_it() {
    let mut state = StartMenuState::new(
        KylverLook::default(),
        fixture_launcher(),
        LauncherConfig {
            confirm_power_actions: false,
            ..LauncherConfig::default()
        },
    );
    state.visible = true;
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();

    for (item_id, query, session_action, footer_key) in destructive_item_cases() {
        select_search_item(&mut menu, query, item_id);
        menu.press(Key::Enter);
        assert_request(&menu, session_action, true);

        select_power_item(&mut menu, item_id);
        menu.key(Key::Enter, shift_mods());
        assert_request(&menu, session_action, true);

        menu.show();
        let footer_pos = menu.center(footer_key);
        menu.click_at(footer_pos, FRAME);
        assert_request(&menu, session_action, true);
    }
}

#[test]
fn conflicting_extension_settings_keep_confirmation_enabled_across_search_session_and_footer() {
    for (launcher_enabled, ext_id, ext_enabled) in [
        (false, "kylver.menu-dialog", true),
        (true, "kylver.power", false),
    ] {
        let mut snap = ServiceHub::offline().snapshot();
        snap.config.launcher.confirm_power_actions = launcher_enabled;
        assert!(snap.config.extensions.set_extension_setting(
            ext_id,
            POWER_CONFIRM_SETTING_KEY,
            serde_json::json!(ext_enabled),
        ));
        snap.launcher = std::sync::Arc::new(fixture_launcher());
        let mut state = StartMenuState::from_snapshot(&snap);
        state.visible = true;
        assert!(state.confirm_power_actions_enabled());

        // Check synced context path too.
        let ctx = SurfaceContext::new(
            START_MENU_ID,
            std::sync::Arc::new(snap),
            None,
            VIEWPORT,
            1.0,
            true,
        );
        let mut synced = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig {
                confirm_power_actions: !launcher_enabled,
                ..LauncherConfig::default()
            },
        );
        assert!(synced.apply_context(&ctx));
        assert!(synced.confirm_power_actions_enabled());

        let mut menu = MenuPanel::visible(state);
        menu.panel.on_keyboard_enter();

        select_search_item(&mut menu, "reboot", "session.reboot");
        menu.key(Key::Enter, shift_mods());
        assert_request(&menu, SessionPowerAction::Reboot, false);

        select_power_item(&mut menu, "session.shutdown");
        menu.press(Key::Enter);
        assert_request(&menu, SessionPowerAction::Shutdown, false);

        menu.show();
        let footer_pos = menu.center("startmenu-power-3");
        menu.click_at(footer_pos, FRAME);
        assert_request(&menu, SessionPowerAction::Reboot, false);

        assert_component_footer_policy(launcher_enabled, Some((ext_id, ext_enabled)), false);
    }
    assert_component_footer_policy(false, None, true);
}

fn component_snapshot(
    launcher_enabled: bool,
    ext_override: Option<(&str, bool)>,
) -> std::sync::Arc<kylver_services::ShellSnapshot> {
    let mut comp_snap = ServiceHub::offline().snapshot();
    comp_snap.config.launcher.confirm_power_actions = launcher_enabled;
    if let Some((ext_id, ext_enabled)) = ext_override {
        assert!(comp_snap.config.extensions.set_extension_setting(
            ext_id,
            POWER_CONFIRM_SETTING_KEY,
            serde_json::json!(ext_enabled),
        ));
    }
    comp_snap.launcher = std::sync::Arc::new(fixture_launcher());
    std::sync::Arc::new(comp_snap)
}

fn click_component_footer_reboot(
    comp_rt: &mut kylver_shell_core::CpuPanelRuntime<kylver_shell_core::ComponentHost>,
    rx: &mpsc::Receiver<ShellAction>,
    expected_skip_confirm: bool,
) {
    use kylver_protocol::shm_ring::PanelGlassSpec;

    let (rx_pos, ry_pos) = comp_rt
        .runtime()
        .find("startmenu-power-3")
        .expect("component footer reboot button");
    comp_rt.set_modifiers(shift_mods(), KeyModifierState::default());
    comp_rt.pointer_move(rx_pos, ry_pos);
    comp_rt.pointer_button(rx_pos, ry_pos, PointerButton::Primary, true);
    comp_rt.pointer_button(rx_pos, ry_pos, PointerButton::Primary, false);
    let _ = comp_rt
        .step_frame(FRAME, PanelGlassSpec::default())
        .expect("component frame after click");
    assert_eq!(
        drain_rx(rx),
        vec![
            ShellAction::HideLauncher,
            ShellAction::RequestSessionAction {
                action: SessionPowerAction::Reboot,
                skip_confirm: expected_skip_confirm,
            },
        ]
    );
}

fn assert_component_footer_policy(
    launcher_enabled: bool,
    ext_override: Option<(&str, bool)>,
    expected_skip_confirm: bool,
) {
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::{ComponentHost, CpuPanelRuntime};

    let comp_ctx = SurfaceContext::new(
        START_MENU_ID,
        component_snapshot(launcher_enabled, ext_override),
        None,
        VIEWPORT,
        1.0,
        true,
    );
    let (comp_tx, comp_rx) = mpsc::channel();
    let comp_disp = ShellDispatcher::from_mpsc(comp_tx);
    let mut comp = StartMenu::new();
    comp.on_context(&comp_ctx);
    assert_eq!(
        comp.state().confirm_power_actions_enabled(),
        !expected_skip_confirm
    );
    let (size, scale) = (comp_ctx.logical_size, comp_ctx.scale);
    let host = ComponentHost::new(Box::new(comp), comp_ctx, comp_disp);
    let mut comp_rt = CpuPanelRuntime::new(
        START_MENU_ID,
        host,
        |host, cx| host.component.view(&host.ctx, cx),
        size,
        scale,
    )
    .expect("component host runtime");
    let _ = comp_rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial component frame");
    click_component_footer_reboot(&mut comp_rt, &comp_rx, expected_skip_confirm);

    // Updating host.ctx without calling on_context must still drive the emitted policy.
    let flipped = !expected_skip_confirm;
    let next_snap = component_snapshot(!flipped, None);
    comp_rt.inspect_state(|host| host.ctx.snapshot = next_snap);
    click_component_footer_reboot(&mut comp_rt, &comp_rx, flipped);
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
