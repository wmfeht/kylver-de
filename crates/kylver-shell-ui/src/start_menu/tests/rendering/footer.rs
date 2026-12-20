// SPDX-License-Identifier: MIT

use super::*;
use view::FooterButtonStyle;

fn component_host_runtime() -> (
    kylver_shell_core::CpuPanelRuntime<ComponentHost>,
    mpsc::Receiver<ShellAction>,
    KylverLook,
) {
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let look = crate::look_from_snapshot(&snap);
    let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let rt = render_component(StartMenu::new(), ctx, dispatcher);
    (rt, rx, look)
}

fn assert_footer_icons<S>(rt: &CpuPanelRuntime<S>) {
    assert!(rt.runtime().find("startmenu-reload-theme-btn").is_none());
    let settings = presented(rt, SETTINGS_BUTTON_KEY);
    let reboot = presented(rt, "startmenu-power-3");
    let icon = |rect| {
        rt.instances()
            .iter()
            .rfind(|inst| is_icon_inside(inst, rect))
    };
    let settings_icon = icon(settings).expect("settings button renders an icon");
    let reboot_icon = icon(reboot).expect("reboot renders an icon");
    assert_ne!(
        settings_icon.uv, reboot_icon.uv,
        "Settings gear icon must not reuse Reboot's refresh icon glyph"
    );
}

#[test]
fn footer_settings_button_replaces_duplicate_reload_icon_and_keeps_ctrl_r() {
    use kylver_kit::icons::IconName;
    use kylver_protocol::shm_ring::PanelGlassSpec;

    // 1. Icon mapping uses IconName::Settings for Settings and only Reboot uses Refresh.
    assert_eq!(view::FOOTER_SETTINGS_ICON, IconName::Settings);
    let refresh_actions: Vec<_> = FOOTER_POWER_ACTIONS
        .iter()
        .filter(|a| view::footer_power_icon(a.kind) == IconName::Refresh)
        .map(|a| a.kind)
        .collect();
    assert_eq!(refresh_actions, vec![PowerActionKind::Reboot]);

    // 2. Direct footer_bar: no reload-theme button, Settings button has distinct icon from
    //    Reboot, emits OpenSettings(None) + HideLauncher, and Ctrl+R still emits ReloadTheme.
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();
    assert_footer_icons(menu.panel.cpu_runtime());
    let a11y_json = menu.panel.cpu_runtime().runtime().a11y_json();
    assert!(
        a11y_json.contains("Settings (Ctrl+,)"),
        "footer Settings button accessibility label must identify Settings"
    );
    assert!(
        !a11y_json.contains("Reload Theme (Ctrl+R)"),
        "footer must not contain removed Reload Theme button label"
    );

    // Ctrl+R continues to reload theme even after footer button replacement.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.shortcut("r", ctrl);
    assert_eq!(menu.actions(), vec![ShellAction::ReloadTheme]);

    // Clicking Settings in footer_bar opens Settings and dismisses the Start Menu.
    menu.click(SETTINGS_BUTTON_KEY, FRAME);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );
    assert!(!menu.state().visible);

    // 3. component_footer_bar: mirrors the same Settings button and omits reload-theme button.
    let (mut comp_rt, comp_rx, _look) = component_host_runtime();
    assert_footer_icons(&comp_rt);
    let (csx, csy) = comp_rt
        .runtime()
        .find(SETTINGS_BUTTON_KEY)
        .expect("component settings center");
    comp_rt.pointer_move(csx, csy);
    comp_rt.pointer_button(csx, csy, PointerButton::Primary, true);
    comp_rt.pointer_button(csx, csy, PointerButton::Primary, false);
    let _ = comp_rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("after component settings click");
    assert_eq!(
        drain_rx(&comp_rx),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );
}

#[test]
fn footer_button_hover_and_press_highlighting_matches_menu_items_and_distinguishes_danger() {
    // 1. Style helper contract holds on both dark and light themes.
    for tokens in [
        SemanticTokens::dark_default(),
        kylver_tokens::presets::kylver_light(),
    ] {
        let look = KylverLook::from_tokens(&tokens);
        check_footer_style(&look);
    }

    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    let srgb = menu.panel.cpu_runtime().runtime().srgb_blend();
    for (key, style) in footer_buttons(&menu.state().look) {
        check_hover_and_press(&mut menu, key, style, srgb);
    }

    let (mut comp_rt, _comp_rx, comp_look) = component_host_runtime();
    let comp_srgb = comp_rt.runtime().srgb_blend();
    for (key, style) in footer_buttons(&comp_look) {
        let rect = presented(&comp_rt, key);
        let (cx, cy) = comp_rt
            .runtime()
            .find(key)
            .expect("component footer button center");
        comp_rt.pointer_move(cx, cy);
        for _ in 0..2 {
            comp_rt.runtime_mut().settle_all();
            comp_rt
                .step_frame(0.25, PanelGlassSpec::default())
                .expect("settle component hover");
        }
        let hovered =
            find_rect_instance(comp_rt.instances(), rect).expect("component hover highlight");
        check_hover(&hovered, key, style, comp_srgb);
    }
}

fn footer_buttons(look: &KylverLook) -> [(&'static str, FooterButtonStyle); 3] {
    let normal = view::footer_button_style(look, false);
    let danger = view::footer_button_style(look, true);
    [
        (SETTINGS_BUTTON_KEY, normal),
        ("startmenu-power-0", normal),
        ("startmenu-power-4", danger),
    ]
}

fn check_footer_style(look: &KylverLook) {
    use rune_kit::TableStyle;
    let normal = view::footer_button_style(look, false);
    let danger = view::footer_button_style(look, true);
    assert_eq!(normal.hover_fill, TableStyle::from_kit(&look.kit).selected);
    assert_eq!(normal.hover_border, look.kit.c.border_focus);
    assert_eq!(normal.press_fill, look.kit.c.pressed);
    assert_eq!(normal.hover_icon, look.kit.c.icon_accent);
    assert_eq!(danger.hover_border, look.border_danger);
    assert_ne!(
        danger.hover_fill, normal.hover_fill,
        "danger hover fill must remain distinct from normal hover fill"
    );
    assert_ne!(
        danger.hover_border, normal.hover_border,
        "danger hover border must remain distinct from normal hover border"
    );
    assert_ne!(
        danger.press_fill, normal.press_fill,
        "danger press fill must remain distinct from normal press fill"
    );
    assert_ne!(
        danger.hover_icon, normal.hover_icon,
        "danger icon must remain visually distinct on hover"
    );
}

fn settle_button(menu: &mut MenuPanel) {
    for _ in 0..2 {
        menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
        menu.frame(0.25);
    }
}

fn check_color(actual: [f32; 4], color: rune::Color, srgb: bool, label: &str) {
    let expected = expected_premul(color, srgb);
    assert!(
        approx_rgba(actual, expected, 0.02),
        "{label} {actual:?} != expected {expected:?}"
    );
}

fn check_hover(hovered: &Instance, key: &str, style: FooterButtonStyle, srgb: bool) {
    assert!(
        hovered.params[0] >= 1.0,
        "{key} hover highlight must paint a visible 1px border"
    );
    check_color(
        hovered.fill,
        style.hover_fill,
        srgb,
        &format!("{key} hover fill"),
    );
    check_color(
        hovered.border,
        style.hover_border,
        srgb,
        &format!("{key} hover border"),
    );
}

fn check_hover_and_press(menu: &mut MenuPanel, key: &str, style: FooterButtonStyle, srgb: bool) {
    let rect = presented(menu.panel.cpu_runtime(), key);
    let (cx, cy) = menu.center(key);
    assert!(
        find_rect_instance(menu.panel.cpu_runtime().instances(), rect).is_none(),
        "{key} must not paint a hover highlight rect at rest"
    );
    menu.panel.on_pointer_move(cx, cy);
    settle_button(menu);
    let instances = menu.panel.cpu_runtime().instances();
    let hovered = find_rect_instance(instances, rect)
        .expect("hovered footer button must paint highlight rect");
    check_hover(&hovered, key, style, srgb);
    let icon = instances
        .iter()
        .rfind(|inst| is_icon_inside(inst, rect))
        .expect("hovered footer button icon");
    check_color(
        icon.fill,
        style.hover_icon,
        srgb,
        &format!("{key} hovered icon color"),
    );

    menu.panel
        .on_pointer_button(cx, cy, PointerButton::Primary, true);
    settle_button(menu);
    // The press scale changes the presented bounds relative to the resting button.
    let pressed = painted_rect(menu.panel.cpu_runtime(), key);
    check_color(
        pressed.fill,
        style.press_fill,
        srgb,
        &format!("{key} press fill"),
    );
    check_color(
        pressed.border,
        style.press_border,
        srgb,
        &format!("{key} press border"),
    );

    // Release off-target so the next button can be tested on this same panel.
    menu.panel.on_pointer_move(0.0, 0.0);
    menu.panel
        .on_pointer_button(0.0, 0.0, PointerButton::Primary, false);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(0.25);
}
