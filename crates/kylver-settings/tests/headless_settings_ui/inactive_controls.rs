// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{BarBackgroundMode, BarDisplayMode};
use kylver_settings::controls::disclosure_trigger_key;
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::collect_search_results;
use kylver_tokens::{MotionOverride, SurfaceEffectsOverride, TransparencyOverride};

fn has_live_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn has_live_text(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn focused_live_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.focused)
        .and_then(|el| el.key)
}

fn enable_all_appearance_effects(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            glow_enabled: Some(true),
            glow_blur: Some(19.0),
            glow_spread: Some(7.0),
            shadow_enabled: Some(true),
            shadow_blur: Some(23.0),
            shadow_spread: Some(5.0),
            shadow_offset_y: Some(-4.0),
            ..SurfaceEffectsOverride::default()
        });
        s.patch_motion(MotionOverride {
            animations_enabled: Some(true),
            workspace_slide_gap: Some(36.0),
            ..MotionOverride::default()
        });
        s.patch_transparency(TransparencyOverride {
            enabled: Some(true),
            surface_opacity: Some(0.85),
            raised_opacity: Some(0.88),
            frosted_glass: Some(true),
            backdrop_blur: Some(28.0),
            unfocused_multiplier: Some(0.75),
            ..TransparencyOverride::default()
        });
        s.update_shell_config(|cfg| {
            cfg.scrollbars.expand_on_hover = true;
            cfg.scrollbars.hover_width = 16;
        });
        true
    });
    let _ = step_expect_frame(rt, "appearance enabled collapsed disclosures");
}

fn assert_appearance_disclosures_collapsed(rt: &Panel) {
    for disc_id in [
        "appearance-transparency-tuning",
        "appearance-glow-tuning",
        "appearance-shadow-tuning",
        "appearance-per-app-transparency",
    ] {
        assert!(has_live_key(rt, &disclosure_trigger_key(disc_id)));
    }
    for hidden_key in [
        "settings-row-backdrop-blur",
        "settings-row-unfocused-multiplier",
        "settings-row-glow-blur",
        "settings-row-glow-spread",
        "settings-row-shadow-blur",
        "settings-row-shadow-spread",
        "settings-row-shadow-offset-y",
        "appearance-trans-rule-add-toggle",
    ] {
        assert!(
            !has_live_key(rt, hidden_key),
            "expected `{hidden_key}` hidden"
        );
    }
}

fn assert_appearance_values_preserved(rt: &mut Panel, expect_trans_enabled: bool) {
    rt.inspect_state(|s| {
        let fx = &s.theme_snapshot.tokens.effects;
        assert!(
            (fx.glow_blur - 19.0).abs() < 1e-4 && (fx.glow_spread - 7.0).abs() < 1e-4,
            "glow tuning values should be preserved"
        );
        assert!(
            (fx.shadow_blur - 23.0).abs() < 1e-4
                && (fx.shadow_spread - 5.0).abs() < 1e-4
                && (fx.shadow_offset_y - (-4.0)).abs() < 1e-4,
            "shadow tuning values should be preserved"
        );
        assert!(
            (s.theme_snapshot.tokens.motion.workspace_slide_gap - 36.0).abs() < 1e-4,
            "workspace slide gap should be preserved"
        );
        let t = &s.theme_snapshot.tokens.transparency;
        assert_eq!(t.is_enabled(), expect_trans_enabled);
        assert!(
            (t.surface_opacity - 0.85).abs() < 1e-4
                && (t.raised_opacity - 0.88).abs() < 1e-4
                && t.frosted_glass,
            "transparency opacities and frosted_glass should be preserved"
        );
        assert!(
            (t.backdrop_blur - 28.0).abs() < 1e-4
                && (t.unfocused_multiplier - 0.75).abs() < 1e-4
                && s.shell_config.scrollbars.hover_width == 16,
            "transparency tuning and scrollbar width should be preserved"
        );
    });
}

fn assert_appearance_inactive_hidden_and_preserved(rt: &mut Panel) {
    for parent in [
        "settings-switch-transparency-enabled",
        "settings-switch-element-glow",
        "settings-switch-drop-shadow",
        "settings-switch-animations",
        "settings-switch-scrollbars-expand",
    ] {
        assert!(has_live_key(rt, parent), "expected parent `{parent}`");
    }
    for hidden in [
        "settings-row-bg-transparency",
        "settings-row-raised-transparency",
        "settings-row-frosted-glass",
        "settings-disclosure-appearance-transparency-tuning",
        "settings-row-bar-glow",
        "settings-disclosure-appearance-glow-tuning",
        "settings-row-glow-blur",
        "settings-row-glow-spread",
        "settings-row-bar-shadow",
        "settings-disclosure-appearance-shadow-tuning",
        "settings-row-shadow-blur",
        "settings-row-shadow-spread",
        "settings-row-shadow-offset-y",
        "settings-row-workspace-slide-gap",
        "settings-row-scrollbars-width",
    ] {
        assert!(!has_live_key(rt, hidden), "expected `{hidden}` hidden");
    }
    assert_appearance_values_preserved(rt, false);
}

struct PrerequisiteExpect<'a> {
    query: &'a str,
    parent_key: &'a str,
    hidden_key: &'a str,
    reason: &'a str,
}

fn assert_filtered_prerequisite(rt: &mut Panel, expect: PrerequisiteExpect<'_>) {
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text(expect.query);
        true
    });
    let _ = step_expect_frame(rt, expect.query);
    assert!(
        has_live_key(rt, "settings-search-results"),
        "expected search results for `{}`",
        expect.query
    );
    assert!(
        !has_live_key(rt, expect.parent_key),
        "page control `{}` must not render beneath search results for `{}`",
        expect.parent_key,
        expect.query
    );
    assert!(
        !has_live_key(rt, expect.hidden_key),
        "expected `{}` hidden for `{}`",
        expect.hidden_key,
        expect.query
    );
    let trimmed_reason = expect
        .reason
        .strip_suffix(" (Off)")
        .or_else(|| expect.reason.strip_suffix(" (On)"))
        .unwrap_or(expect.reason);
    assert!(
        has_live_text(rt, trimmed_reason),
        "expected `{}` for `{}`",
        trimmed_reason,
        expect.query
    );
}

#[test]
fn appearance_inactive_effects_collapse_preserve_values_and_use_disclosures() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (760.0, 520.0));
    enable_all_appearance_effects(&mut rt);
    assert_appearance_disclosures_collapsed(&rt);

    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            glow_enabled: Some(false),
            shadow_enabled: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        s.patch_motion(MotionOverride {
            animations_enabled: Some(false),
            ..MotionOverride::default()
        });
        s.set_transparency_enabled(false);
        s.update_shell_config(|cfg| cfg.scrollbars.expand_on_hover = false);
        true
    });
    let _ = step_expect_frame(&mut rt, "appearance inactive parents off");
    assert_appearance_inactive_hidden_and_preserved(&mut rt);

    assert_filtered_prerequisite(
        &mut rt,
        PrerequisiteExpect {
            query: "glow blur",
            parent_key: "settings-switch-element-glow",
            hidden_key: "settings-row-glow-blur",
            reason: "Requires Element glow (Off)",
        },
    );
    assert_filtered_prerequisite(
        &mut rt,
        PrerequisiteExpect {
            query: "expanded scrollbar width",
            parent_key: "settings-switch-scrollbars-expand",
            hidden_key: "settings-row-scrollbars-width",
            reason: "Requires Expand scrollbars on hover (Off)",
        },
    );

    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        s.set_transparency_enabled(true);
        true
    });
    let _ = step_expect_frame(&mut rt, "transparency re-enabled");
    assert!(rt.inspect_state(|s| s.look.transparency.enabled));
    assert_appearance_values_preserved(&mut rt, true);
}

#[test]
fn frosted_glass_off_when_opacities_opaque_moves_focus_to_transparency_parent() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (760.0, 1200.0));
    let _ = rt.update_state(|s, _| {
        s.patch_transparency(TransparencyOverride {
            enabled: Some(true),
            surface_opacity: Some(1.0),
            raised_opacity: Some(1.0),
            frosted_glass: Some(true),
            ..TransparencyOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "frosted glass only transparency on");
    let _ = rt.update_state(|_, tx| {
        tx.focus("settings-switch-frosted-glass", true);
        true
    });
    let _ = step_expect_frame(&mut rt, "focus frosted glass switch");
    assert_eq!(
        focused_live_key(&rt).as_deref(),
        Some("settings-switch-frosted-glass")
    );
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "disable frosted glass via keyboard");
    let unmounted = !has_live_key(&rt, "settings-switch-frosted-glass")
        && !has_live_key(&rt, "settings-disclosure-appearance-transparency-tuning");
    assert!(
        unmounted,
        "expected frosted glass and tuning disclosure unmounted"
    );
    assert_eq!(
        focused_live_key(&rt).as_deref(),
        Some("settings-switch-transparency-enabled")
    );
    assert!(rt.inspect_state(|s| !s.theme_snapshot.tokens.transparency.is_enabled()));

    let _ = rt.update_state(|s, _| {
        s.set_transparency_enabled(true);
        true
    });
    assert!(rt.inspect_state(|s| s.theme_snapshot.tokens.transparency.is_enabled()));
}

#[test]
fn transparent_bar_with_decoration_override_hides_effect_link_and_reports_parent() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (760.0, 1200.0));
    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| cfg.bar.background = BarBackgroundMode::Transparent);
        s.patch_effects(SurfaceEffectsOverride {
            bar_decoration_effects: Some(true),
            glow_enabled: Some(false),
            shadow_enabled: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "transparent bar override with effects off");
    assert!(!has_live_key(&rt, "settings-row-bar-glow"));
    assert!(!has_live_key(&rt, "settings-row-bar-shadow"));

    for (query, id, expected_parent) in [
        ("bar glow", "bar-glow", "Element glow"),
        ("bar shadow", "bar-shadow", "Drop shadow"),
    ] {
        let hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse(query)));
        let hit = hits
            .iter()
            .find(|h| h.id == id)
            .unwrap_or_else(|| panic!("missing `{id}` hit for `{query}`"));
        let parent = hit.parent.as_ref().expect("expected parent dependency");
        assert_eq!(parent.label, expected_parent);
        assert!(!parent.satisfied);
        assert_eq!(parent.state_label.as_ref(), "Off");
    }
}

#[test]
fn disclosure_collapse_and_parent_switch_return_focus_to_parent() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (760.0, 1200.0));
    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            glow_enabled: Some(true),
            ..SurfaceEffectsOverride::default()
        });
        s.search_query.replace_text("glow blur");
        true
    });
    let _ = step_expect_frame(&mut rt, "search glow blur with glow on");
    click_control(
        &mut rt,
        "settings-search-result-glow-blur",
        "open glow blur search hit",
    );
    assert!(has_live_key(&rt, "settings-row-glow-blur"));
    assert_eq!(
        focused_live_key(&rt).as_deref(),
        Some("appearance-glow-blur")
    );

    click_control(
        &mut rt,
        &disclosure_trigger_key("appearance-glow-tuning"),
        "collapse glow tuning disclosure",
    );
    assert!(!has_live_key(&rt, "settings-row-glow-blur"));
    assert_eq!(
        focused_live_key(&rt).as_deref(),
        Some("settings-disclosure-appearance-glow-tuning")
    );

    click_control(
        &mut rt,
        &disclosure_trigger_key("appearance-glow-tuning"),
        "re-expand glow tuning disclosure",
    );
    let _ = rt.update_state(|_, tx| {
        tx.focus("appearance-glow-blur", true);
        true
    });
    let _ = step_expect_frame(&mut rt, "focus glow blur child before parent toggle");
    click_control(
        &mut rt,
        "settings-switch-element-glow",
        "turn off Element glow parent switch",
    );
    assert!(!has_live_key(&rt, "settings-row-glow-blur"));
    assert_eq!(
        focused_live_key(&rt).as_deref(),
        Some("settings-switch-element-glow")
    );
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "re-enable Element glow via keyboard");
    assert!(rt.inspect_state(|s| s.look.effects.glow_on));
}

#[test]
fn bar_and_launcher_hide_inactive_children_and_preserve_values() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, (760.0, 520.0));
    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| {
            cfg.bar.floating = false;
            cfg.bar.floating_margin_x = 18.0;
            cfg.bar.floating_margin_y = 14.0;
            cfg.bar.display_mode = BarDisplayMode::All;
            cfg.bar.display_output = Some("DP-1".to_owned());
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "bar docked all monitors");
    assert!(!has_live_key(&rt, "settings-row-bar-floating-mx"));
    assert!(!has_live_key(&rt, "settings-row-bar-floating-my"));
    assert!(!has_live_key(&rt, "settings-row-bar-display-output"));

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("floating margin");
        true
    });
    let _ = step_expect_frame(&mut rt, "bar filtered floating margin");
    assert!(has_live_key(&rt, "settings-search-result-bar-floating-mx"));
    assert!(!has_live_key(&rt, "settings-switch-bar-floating"));
    assert!(!has_live_key(&rt, "settings-row-bar-floating-mx"));
    assert!(has_live_text(&rt, "Requires Floating bar"));

    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        s.set_bar_display_mode(BarDisplayMode::Output);
        s.displays.outputs.clear();
        true
    });
    let _ = step_expect_frame(&mut rt, "bar specific mode no displays");
    assert!(has_live_text(&rt, "no displays are currently detected"));
    rt.inspect_state(|s| {
        assert!((s.shell_config.bar.floating_margin_x - 18.0).abs() < 1e-4);
        assert!((s.shell_config.bar.floating_margin_y - 14.0).abs() < 1e-4);
        assert_eq!(s.shell_config.bar.display_output.as_deref(), Some("DP-1"));
    });

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Launcher);
        s.update_shell_config(|cfg| {
            cfg.launcher.top_inset_auto = true;
            cfg.launcher.top_inset_px = 42.0;
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "launcher auto inset on");
    assert!(has_live_key(&rt, "settings-switch-launcher-top-inset-auto"));
    assert!(!has_live_key(&rt, "settings-row-launcher-top-inset-custom"));
    assert!(rt.inspect_state(|s| (s.shell_config.launcher.top_inset_px - 42.0).abs() < 1e-4));
}

fn assert_charge_limit_search_parent(rt: &mut Panel) {
    let charge_hits = rt.inspect_state(|s| {
        collect_search_results(s, &SearchQuery::parse("charge limit threshold"))
    });
    let charge_hit = charge_hits
        .iter()
        .find(|h| h.id == "power-charge-limit-pct")
        .expect("missing power-charge-limit-pct hit");
    let parent = charge_hit
        .parent
        .as_ref()
        .expect("missing charge limit parent dependency");
    assert_eq!(parent.label, "Charge limit");
    assert!(!parent.satisfied && parent.state_label.as_ref() == "Off");
    assert_eq!(parent.scroll_key, "settings-row-power-charge-limit-enabled");
    assert_eq!(
        parent.focus_key,
        "settings-switch-power-charge-limit-enabled"
    );
    assert!(parent.reason.contains("Charge limit"));
}

#[test]
fn notifications_power_displays_and_input_hide_inactive_children() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Notifications, (760.0, 520.0));
    let _ = rt.update_state(|s, _| {
        let mut cfg = s.shell_config.notifications.clone();
        cfg.persist_history = false;
        cfg.history_limit = 220;
        s.set_notifications_config(cfg);
        true
    });
    let _ = step_expect_frame(&mut rt, "notifications persist off");
    assert!(has_live_key(
        &rt,
        "settings-switch-notifications-persist-history"
    ));
    assert!(!has_live_key(
        &rt,
        "settings-row-notifications-history-limit"
    ));
    assert_eq!(
        rt.inspect_state(|s| s.shell_config.notifications.history_limit),
        220
    );

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("history limit");
        true
    });
    let _ = step_expect_frame(&mut rt, "notifications filtered history limit");
    assert!(!has_live_key(
        &rt,
        "settings-row-notifications-history-limit"
    ));
    assert!(has_live_text(&rt, "Requires Persist notification history"));

    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        s.navigate_to(SettingsPage::PowerLock);
        s.power_lock.power.battery.is_present = true;
        s.power_set_charge_limit(false, 80);
        s.set_suspend_timeout_secs(0);
        s.set_suspend_on_battery_only(true);
        true
    });
    let _ = step_expect_frame(&mut rt, "power suspend off");
    assert!(!has_live_key(
        &rt,
        "settings-row-power-idle-suspend-battery-only"
    ));
    assert!(!has_live_key(&rt, "settings-row-power-charge-limit-pct"));
    rt.inspect_state(|s| {
        assert!(s.shell_config.idle.suspend_on_battery_only);
        assert_eq!(s.power_lock.charge_limit_pct, 80);
    });
    assert_charge_limit_search_parent(&mut rt);

    assert_displays_and_input_hidden(&mut rt);
}

fn assert_displays_and_input_hidden(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Displays);
        let mut nl = s.displays.night_light.clone();
        nl.enabled = false;
        nl.mode = "schedule".to_owned();
        nl.target_night_kelvin = 3400;
        s.set_night_light(nl);
        true
    });
    let _ = step_expect_frame(rt, "displays night light off");
    assert!(has_live_key(
        rt,
        "settings-switch-displays-night-light-enabled"
    ));
    assert!(!has_live_key(
        rt,
        "settings-row-displays-night-light-schedule"
    ));
    assert!(!has_live_key(
        rt,
        "settings-row-displays-night-light-kelvin"
    ));
    let start_hits =
        rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("start hour")));
    let start_hit = start_hits
        .iter()
        .find(|h| h.id == "displays-night-light-start")
        .expect("missing start hour hit");
    assert_eq!(
        start_hit.parent.as_ref().map(|p| p.label),
        Some("Night Light")
    );
    assert_eq!(
        rt.inspect_state(|s| s.displays.night_light.target_night_kelvin),
        3400
    );

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Input);
        s.update_input_config(|cfg| {
            cfg.touchpad.tap = false;
            cfg.touchpad.tap_and_drag = true;
        });
        true
    });
    let _ = step_expect_frame(rt, "input tap off");
    assert!(has_live_key(rt, "settings-switch-input-touchpad-tap"));
    assert!(has_live_key(rt, "settings-row-input-touchpad-tap-and-drag"));
    assert_bar_effect_switch_state(
        rt,
        "settings-switch-input-touchpad-tap-and-drag",
        true,
        "input tap off disables tap-and-drag",
    );
    assert!(rt.inspect_state(|s| s.input_config.config.touchpad.tap_and_drag));
}

fn find_a11y_switch(tree: &rune::rune_a11y::TreeUpdate, name: &str) -> rune::rune_a11y::Node {
    tree.nodes
        .iter()
        .map(|(_, node)| node)
        .find(|n| n.role() == rune::rune_a11y::Role::Switch && n.label() == Some(name))
        .cloned()
        .unwrap_or_else(|| panic!("missing a11y switch `{name}`"))
}

fn assert_bar_effect_switch_state(rt: &Panel, key: &str, expected_disabled: bool, label: &str) {
    let el = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{label}: missing `{key}`"));
    assert_eq!(el.disabled, expected_disabled, "{label}: `{key}` disabled");
    assert_eq!(
        el.focusable, !expected_disabled,
        "{label}: `{key}` focusable"
    );
}

fn assert_locked_a11y(rt: &Panel) {
    let tree = rt.runtime().accessibility_tree();
    let glow = find_a11y_switch(&tree, "Apply glow to bar");
    let shadow = find_a11y_switch(&tree, "Apply shadow to bar");
    assert_eq!(glow.toggled(), Some(rune::rune_a11y::Toggled::False));
    assert_eq!(shadow.toggled(), Some(rune::rune_a11y::Toggled::True));
    assert!(glow.is_disabled() && shadow.is_disabled());
    let glow_desc = glow.description().unwrap_or("");
    let shadow_desc = shadow.description().unwrap_or("");
    assert!(
        glow_desc.contains("Inherited from Default: Off")
            && glow_desc.contains("Saved override: On"),
        "unexpected glow a11y description: {glow_desc:?}"
    );
    assert!(
        shadow_desc.contains("Inherited from Default: On")
            && shadow_desc.contains("Saved override: Off"),
        "unexpected shadow a11y description: {shadow_desc:?}"
    );
}

fn assert_locked_clicks_noop(rt: &mut Panel) {
    let (gx, gy) = rt.runtime().find("settings-switch-bar-glow").expect("glow");
    let (sx, sy) = rt
        .runtime()
        .find("settings-switch-bar-shadow")
        .expect("shadow");
    for (x, y) in [(gx, gy), (sx, sy)] {
        dispatch_pointer_button(rt, x, y, PointerButton::Primary, true);
        dispatch_pointer_button(rt, x, y, PointerButton::Primary, false);
    }
    let _ = step_expect_frame(rt, "clicking locked switches does not mutate");
    rt.inspect_state(|s| {
        let fx = &s.theme_snapshot.tokens.effects;
        assert!(fx.bar_glow && !fx.bar_shadow);
    });
}

fn assert_bar_shadow_search_hit(rt: &mut Panel) {
    let hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("bar shadow")));
    let bar_hit = hits
        .iter()
        .find(|h| h.page == SettingsPage::Bar && h.id == "bar-shadow")
        .expect("missing Bar search hit for bar shadow");
    assert_eq!(bar_hit.destination, "Bar \u{00B7} Shadow & Glow");
    assert_eq!(bar_hit.focus_key, "settings-switch-bar-decoration-effects");
    assert_eq!(bar_hit.current_value, "Overridden by decoration");
}

fn assert_floating_shell_inherit_locks_both(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| cfg.bar.floating = true);
        s.patch_effects(SurfaceEffectsOverride {
            bar_decoration_effects: Some(false),
            shell_inherit_decorations: Some(true),
            glow_enabled: Some(true),
            shadow_enabled: Some(true),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    let _ = step_expect_frame(rt, "floating shell inherit locks both effects");
    assert_bar_effect_switch_state(rt, "settings-switch-bar-glow", true, "shell-inherit");
    assert_bar_effect_switch_state(rt, "settings-switch-bar-shadow", true, "shell-inherit");
    let floating_tree = rt.runtime().accessibility_tree();
    let f_glow = find_a11y_switch(&floating_tree, "Apply glow to bar");
    assert!(
        f_glow
            .description()
            .unwrap_or("")
            .contains("Inherited from Default \u{00B7} Floating"),
        "expected floating source in a11y description: {:?}",
        f_glow.description()
    );
}

#[test]
fn bar_glow_and_shadow_both_lock_when_inherited_preserve_overrides_and_report_effective_a11y() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, (1440.0, 1200.0));
    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            bar_decoration_effects: Some(false),
            glow_enabled: Some(true),
            shadow_enabled: Some(true),
            bar_glow: Some(true),
            bar_shadow: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "bar effects editable without inheritance");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-glow", false, "not inherited");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-shadow", false, "not inherited");
    click_control(
        &mut rt,
        "settings-switch-bar-shadow",
        "flip saved shadow on",
    );
    click_control(
        &mut rt,
        "settings-switch-bar-shadow",
        "flip saved shadow off",
    );

    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            bar_decoration_effects: Some(true),
            glow_enabled: Some(false),
            shadow_enabled: Some(true),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "bar effects locked when inherited");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-glow", true, "inherited");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-shadow", true, "inherited");
    assert_locked_a11y(&rt);
    assert_locked_clicks_noop(&mut rt);

    click_control(
        &mut rt,
        "settings-switch-bar-decoration-effects",
        "inherit off",
    );
    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            glow_enabled: Some(true),
            shadow_enabled: Some(true),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "both editable again with saved overrides");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-glow", false, "re-enabled");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-shadow", false, "re-enabled");
    click_control(
        &mut rt,
        "settings-switch-bar-decoration-effects",
        "inherit on",
    );
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-glow", true, "re-inherited");
    assert_bar_effect_switch_state(&rt, "settings-switch-bar-shadow", true, "re-inherited");
    assert_bar_shadow_search_hit(&mut rt);
    assert_floating_shell_inherit_locks_both(&mut rt);
}
