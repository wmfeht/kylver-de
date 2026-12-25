// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::BarDisplayMode;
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
            surface_opacity: Some(0.85),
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
    rt.inspect_state(|s| {
        let fx = &s.theme_snapshot.tokens.effects;
        assert!((fx.glow_blur - 19.0).abs() < 1e-4);
        assert!((fx.glow_spread - 7.0).abs() < 1e-4);
        assert!((fx.shadow_blur - 23.0).abs() < 1e-4);
        assert!((fx.shadow_spread - 5.0).abs() < 1e-4);
        assert!((fx.shadow_offset_y - (-4.0)).abs() < 1e-4);
        assert!((s.theme_snapshot.tokens.motion.workspace_slide_gap - 36.0).abs() < 1e-4);
        assert!((s.theme_snapshot.tokens.transparency.backdrop_blur - 28.0).abs() < 1e-4);
        assert!((s.theme_snapshot.tokens.transparency.unfocused_multiplier - 0.75).abs() < 1e-4);
        assert_eq!(s.shell_config.scrollbars.hover_width, 16);
    });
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

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("glow blur");
        true
    });
    let _ = step_expect_frame(&mut rt, "filtered glow blur with glow off");
    assert!(has_live_key(&rt, "settings-switch-element-glow"));
    assert!(!has_live_key(&rt, "settings-row-glow-blur"));
    assert!(has_live_text(&rt, "Requires Element glow (Off)"));

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("expanded scrollbar width");
        true
    });
    let _ = step_expect_frame(&mut rt, "filtered scrollbar width with expand off");
    assert!(has_live_key(&rt, "settings-switch-scrollbars-expand"));
    assert!(!has_live_key(&rt, "settings-row-scrollbars-width"));
    assert!(has_live_text(
        &rt,
        "Requires Expand scrollbars on hover (Off)"
    ));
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
    assert!(has_live_key(&rt, "settings-switch-bar-floating"));
    assert!(!has_live_key(&rt, "settings-row-bar-floating-mx"));
    assert!(has_live_text(&rt, "Requires Floating bar (Off)"));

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
    assert!(has_live_text(
        &rt,
        "Requires Persist notification history (Off)"
    ));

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
    assert!(!has_live_key(
        rt,
        "settings-row-input-touchpad-tap-and-drag"
    ));
    assert!(rt.inspect_state(|s| s.input_config.config.touchpad.tap_and_drag));
}
