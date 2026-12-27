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

fn assert_footer_icon_aligned<S>(
    rt: &CpuPanelRuntime<S>,
    key: &str,
    footer: [f32; 4],
    scale: f32,
) -> Instance {
    let footer_mid = footer[1] + footer[3] * 0.5;
    let rect = presented(rt, key);
    assert!(rect[2] >= 28.0 && rect[3] >= 28.0, "{key} size {rect:?}");
    assert!(rect[1] >= footer[1] && rect[1] + rect[3] <= footer[1] + footer[3]);
    let scaled = rect.map(|v| v * scale);
    let inst = rt
        .instances()
        .iter()
        .copied()
        .rfind(|inst| is_icon_inside(inst, scaled))
        .unwrap_or_else(|| panic!("{key} must render an icon"));
    let icon_mid = (inst.rect[1] + inst.rect[3] * 0.5) / scale;
    assert!(
        (icon_mid - footer_mid).abs() <= 1.0,
        "{key} icon center {icon_mid} != footer center {footer_mid}"
    );
    inst
}

fn assert_footer_controls<S>(rt: &CpuPanelRuntime<S>, scale: f32) {
    assert!(rt.runtime().find("startmenu-reload-theme-btn").is_none());
    let footer = presented(rt, "startmenu-footer");
    if let Some((all_apps, _)) = rt.runtime().presented("startmenu-all-apps-btn") {
        let header = presented(rt, "startmenu-header");
        assert!(
            all_apps[1] >= header[1] - 0.5
                && all_apps[1] + all_apps[3] <= header[1] + header[3] + 0.5
        );
        assert!(all_apps[1] + all_apps[3] <= footer[1] + 0.5);
    }
    let settings_icon = assert_footer_icon_aligned(rt, SETTINGS_BUTTON_KEY, footer, scale);
    let reboot_icon = assert_footer_icon_aligned(rt, REBOOT_BUTTON_KEY, footer, scale);
    assert_ne!(
        settings_icon.uv, reboot_icon.uv,
        "Settings gear icon must not reuse Reboot icon glyph"
    );
    for action in FOOTER_POWER_ACTIONS {
        let _ = assert_footer_icon_aligned(rt, action.key, footer, scale);
    }
    assert!(
        rt.runtime().find("startmenu-footer-logo").is_none(),
        "compact footer must omit stacked brand mark"
    );
    assert!(
        rt.runtime().find("startmenu-result-count").is_none(),
        "footer must omit redundant item count badge on Home"
    );
}

fn assert_footer_icon_mappings() {
    use kylver_kit::icons::IconName;

    assert_eq!(view::FOOTER_SETTINGS_ICON, IconName::Settings);
    assert_eq!(
        view::footer_power_icon(PowerActionKind::Lock),
        IconName::Lock
    );
    assert_eq!(
        view::footer_power_icon(PowerActionKind::Suspend),
        IconName::Moon
    );
    assert_eq!(
        view::footer_power_icon(PowerActionKind::Logout),
        IconName::LogOut
    );
    assert_eq!(
        view::footer_power_icon(PowerActionKind::Reboot),
        IconName::RotateCcw
    );
    assert_eq!(
        view::footer_power_icon(PowerActionKind::Shutdown),
        IconName::Power
    );
}

fn click_component_button(rt: &mut CpuPanelRuntime<ComponentHost>, key: &str) {
    let (cx, cy) = rt.runtime().find(key).expect("component footer button");
    rt.pointer_move(cx, cy);
    rt.pointer_button(cx, cy, PointerButton::Primary, true);
    rt.pointer_button(cx, cy, PointerButton::Primary, false);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("after component click");
}

fn assert_component_footer_actions() {
    let (mut comp_rt, comp_rx, _look) = component_host_runtime();
    assert_footer_controls(&comp_rt, 1.0);
    click_component_button(&mut comp_rt, SETTINGS_BUTTON_KEY);
    assert_eq!(
        drain_rx(&comp_rx),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );
    for action in FOOTER_POWER_ACTIONS {
        click_component_button(&mut comp_rt, action.key);
        assert_eq!(
            drain_rx(&comp_rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: session_power_action_for(action.kind),
                    skip_confirm: matches!(action.kind, PowerActionKind::Lock),
                },
            ],
            "component footer click for {}",
            action.label
        );
    }
}

#[test]
fn footer_restores_all_six_action_icons_and_removes_logo_box_and_count_pill() {
    assert_footer_icon_mappings();

    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    assert_footer_controls(menu.panel.cpu_runtime(), 1.0);
    let a11y_json = menu.panel.cpu_runtime().runtime().a11y_json();
    for label in [
        "Settings",
        "Lock",
        "Suspend",
        "Log Out",
        "Reboot",
        "Shut Down",
    ] {
        assert!(a11y_json.contains(label), "missing a11y label {label}");
    }
    assert!(!a11y_json.contains("Reload Theme (Ctrl+R)"));

    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.shortcut("r", ctrl);
    assert_eq!(menu.actions(), vec![ShellAction::ReloadTheme]);

    menu.shortcut(",", ctrl);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );
    assert!(!menu.state().visible);

    menu.show();
    menu.click(SETTINGS_BUTTON_KEY, FRAME);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );
    assert!(!menu.state().visible);

    for action in FOOTER_POWER_ACTIONS {
        menu.show();
        menu.click(action.key, FRAME);
        assert_eq!(
            menu.actions(),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: session_power_action_for(action.kind),
                    skip_confirm: matches!(action.kind, PowerActionKind::Lock),
                },
            ],
            "interactive footer click for {}",
            action.label
        );
        assert!(!menu.state().visible);
    }

    assert_component_footer_actions();
}

fn assert_distinct_browse_icons(menu: &MenuPanel, ordered: &[(String, String)]) {
    let rt = menu.panel.cpu_runtime();
    let mut seen_uvs = std::collections::HashSet::new();
    for (idx, (item_id, _)) in ordered.iter().enumerate() {
        let rect = presented(rt, &row_element_key(idx));
        let icon = rt
            .instances()
            .iter()
            .find(|inst| is_icon_inside(inst, rect) && inst.rect[0] < rect[0] + 44.0)
            .unwrap_or_else(|| panic!("row {item_id} must render a leading icon"));
        let uv_key = icon.uv.map(f32::to_bits);
        assert!(
            seen_uvs.insert(uv_key),
            "theme {} row {item_id} reuses another destination's icon",
            menu.state().look.name
        );
    }
}

#[test]
fn home_browse_groups_distinct_icons_and_footer_descriptions_work_in_both_themes() {
    use kylver_tokens::kylver_light;

    for tokens in [SemanticTokens::dark_default(), kylver_light()] {
        let mut state = fixture_state();
        state.look = KylverLook::from_tokens(&tokens);
        let mut menu = MenuPanel::visible(state);
        menu.panel.on_keyboard_enter();
        menu.click(ALL_APPS_BUTTON_KEY, FRAME);
        menu.frame(FRAME);

        let ordered: Vec<(String, String)> = menu
            .state()
            .browse_rows
            .iter()
            .map(|r| (r.item_id.clone(), r.label.clone()))
            .collect();
        assert_eq!(
            ordered,
            vec![
                ("apps".to_owned(), "Apps".to_owned()),
                ("windows".to_owned(), "Open Windows".to_owned()),
                ("recent".to_owned(), "Recent Files".to_owned()),
                ("appearance".to_owned(), "Appearance".to_owned()),
                ("utilities".to_owned(), "Utilities".to_owned()),
                ("settings".to_owned(), "Settings".to_owned()),
                ("session".to_owned(), "Session & Power".to_owned()),
            ]
        );
        assert_distinct_browse_icons(&menu, &ordered);

        let session_idx = ordered.len() - 1;
        menu.update(|s| s.select_browse_row(session_idx));
        menu.frame(FRAME);
        menu.press(Key::Enter);
        menu.frame(FRAME);
        let power_labels: Vec<String> = menu
            .state()
            .browse_rows
            .iter()
            .map(|r| r.label.clone())
            .collect();
        assert_eq!(
            power_labels,
            vec!["Lock", "Suspend", "Log Out", "Reboot", "Shut Down"]
        );
        let reboot = menu
            .state()
            .browse_rows
            .iter()
            .find(|r| r.item_id == "session.reboot")
            .expect("session.reboot row");
        assert_eq!(
            kylver_kit::icons::IconName::from_id(&reboot.icon),
            Some(kylver_kit::icons::IconName::RotateCcw)
        );
        assert_ne!(
            kylver_kit::icons::IconName::from_id(&reboot.icon),
            Some(kylver_kit::icons::IconName::Refresh)
        );
    }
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

    let mut menu = MenuPanel::default_visible();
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

fn footer_buttons(look: &KylverLook) -> [(&'static str, FooterButtonStyle); 6] {
    let normal = view::footer_button_style(look, false);
    let danger = view::footer_button_style(look, true);
    [
        (SETTINGS_BUTTON_KEY, normal),
        (LOCK_BUTTON_KEY, normal),
        (SUSPEND_BUTTON_KEY, normal),
        (LOGOUT_BUTTON_KEY, normal),
        (REBOOT_BUTTON_KEY, normal),
        (SHUTDOWN_BUTTON_KEY, danger),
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
    menu.panel.on_pointer_move(cx, cy);
    settle_button(menu);
    let instances = menu.panel.cpu_runtime().instances();
    let hovered = find_rect_instance(instances, rect)
        .expect("hovered footer button must paint highlight rect");
    check_hover(&hovered, key, style, srgb);
    let icon = instances
        .iter()
        .find(|inst| is_icon_inside(inst, rect))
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

fn find_keycap_rects_inside(
    rt: &CpuPanelRuntime<StartMenuState>,
    hint_rect: [f32; 4],
) -> Vec<Instance> {
    rt.instances()
        .iter()
        .copied()
        .filter(|inst| {
            inst.params[1] == 0.0
                && inst.rect[0] >= hint_rect[0] - 0.5
                && inst.rect[1] >= hint_rect[1] - 0.5
                && inst.rect[0] + inst.rect[2] <= hint_rect[0] + hint_rect[2] + 0.5
                && inst.rect[1] + inst.rect[3] <= hint_rect[1] + hint_rect[3] + 0.5
                && inst.rect[2] >= 20.0
                && inst.rect[3] >= 18.0
                && inst.params[0] >= 1.0
        })
        .collect()
}

fn assert_keycap_contrast_and_geometry(tokens: &SemanticTokens, roundness: f32) {
    let mut themed = tokens.clone();
    themed.roundness = roundness;
    let look = KylverLook::from_tokens(&themed);
    let footer_bg = crate::composite_srgb_over(view::omacast_footer_fill(&look), look.bg_overlay);
    let border_ratio = crate::linear_contrast_ratio(view::keycap_border(&look), footer_bg);
    assert!(
        border_ratio >= 3.0,
        "{} keycap border contrast {border_ratio:.2} < 3.0 against footer",
        look.name
    );
    assert_ne!(
        view::keycap_fill(&look),
        view::omacast_footer_fill(&look),
        "{} keycap fill must stay distinct from footer fill",
        look.name
    );

    let mut state = fixture_state();
    state.look = look.clone();
    let menu = MenuPanel::visible(state);
    let rt = menu.panel.cpu_runtime();
    assert_footer_controls(rt, 1.0);
    let title = presented(rt, "startmenu-footer-title");
    let hint = presented(rt, "startmenu-footer-hint");
    let actions = presented(rt, "startmenu-footer-actions");

    let lead_gap = hint[0] - (title[0] + title[2]);
    let trailing_gap = actions[0] - (hint[0] + hint[2]);
    assert!(
        (16.0..=24.0).contains(&lead_gap),
        "{} roundness={roundness}: keycaps must anchor left beside title (gap={lead_gap:.1})",
        look.name
    );
    assert!(
        trailing_gap > lead_gap * 2.0,
        "{} roundness={roundness}: expected generous breathing room before actions (lead={lead_gap:.1}, trailing={trailing_gap:.1})",
        look.name
    );
    assert_keycap_radii_and_arrows(rt, hint, &look, roundness);
}

fn assert_keycap_radii_and_arrows(
    rt: &CpuPanelRuntime<StartMenuState>,
    hint: [f32; 4],
    look: &KylverLook,
    roundness: f32,
) {
    let caps = find_keycap_rects_inside(rt, hint);
    assert_eq!(caps.len(), 2, "expected Return and Alt+Arrows keycaps");
    let expected_radius = view::radius_px(look, 3.0);
    for cap in &caps {
        assert!(
            (cap.radii[0] - expected_radius).abs() <= 0.05,
            "{} roundness={roundness}: keycap radius {} != expected xs {expected_radius}",
            look.name,
            cap.radii[0]
        );
    }

    let return_icons: Vec<&Instance> = rt
        .instances()
        .iter()
        .filter(|inst| is_icon_inside(inst, caps[0].rect))
        .collect();
    let arrow_icons: Vec<&Instance> = rt
        .instances()
        .iter()
        .filter(|inst| is_icon_inside(inst, caps[1].rect))
        .collect();
    assert!(
        return_icons
            .iter()
            .any(|inst| (inst.rect[3] - 12.0).abs() <= 0.5),
        "expected full 12px Return icon inside keycap"
    );
    let full_arrows = arrow_icons
        .iter()
        .filter(|inst| (inst.rect[3] - 12.0).abs() <= 0.5)
        .count();
    assert_eq!(
        full_arrows, 2,
        "expected both Alt+←→ arrow icons at full 12px, got {arrow_icons:?}"
    );
}

#[test]
fn footer_keycaps_anchor_left_use_xs_radius_full_arrows_and_high_contrast_border() {
    for tokens in [
        SemanticTokens::dark_default(),
        kylver_tokens::presets::kylver_light(),
    ] {
        for roundness in [1.0_f32, 0.6_f32, 0.0_f32] {
            assert_keycap_contrast_and_geometry(&tokens, roundness);
        }
    }
}
