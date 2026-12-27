// SPDX-License-Identifier: MIT

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::Key;
use serde_json::json;

fn popup(profile: FixtureProfile, edge: BarEdge, viewport_size: (f32, f32)) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        edge: Some(edge),
        viewport_size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
        ),
        embedded_fonts: true,
        open_panel: Some("kylver.power".into()),
        ..HarnessConfig::default()
    })
    .expect("open power panel")
}

fn card(harness: &HeadlessHarness) -> [f32; 4] {
    harness
        .element_rect("luau-panel-card:kylver.power")
        .expect("power card")
}

fn power_button_label(harness: &HeadlessHarness) -> String {
    harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau-bar:kylver.power:power_bar_btn"))
        .expect("power bar button")
        .accessible_name
        .expect("power button label")
}

fn assert_no_session_buttons(harness: &HeadlessHarness) {
    let elements = harness.elements();
    for name in ["Lock", "Suspend", "Log Out", "Reboot", "Shut Down"] {
        assert!(
            !elements.iter().any(|el| {
                !el.exiting
                    && el
                        .key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("luau:kylver.power:"))
                    && el.accessible_name.as_deref() == Some(name)
            }),
            "Power panel must not expose {name}"
        );
    }
    assert!(
        !elements.iter().any(|el| {
            !el.exiting
                && el
                    .key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("luau:kylver.power:power_session_"))
        }),
        "Power panel must not contain hidden session tab stops"
    );
}

#[test]
fn bottom_popup_fits_the_same_content_as_top_and_keeps_the_gap() {
    let top = popup(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    let bottom = popup(FixtureProfile::Rich, BarEdge::Bottom, (1440.0, 900.0));
    let [x, y, w, h] = card(&bottom);
    assert_eq!(h, card(&top)[3]);
    assert_eq!(y + h, 900.0 - 30.0 - 8.0);
    let [px, py, pw, ph] = bottom
        .element_rect("luau:kylver.power:power_panel_root")
        .expect("power panel body");
    assert_eq!(px - x, x + w - px - pw);
    assert_eq!(py - y, y + h - py - ph);
    let label = power_button_label(&bottom);
    assert!(label.starts_with("Power:"), "{label}");
    assert!(!label.contains("Session"), "{label}");
    assert_no_session_buttons(&bottom);
}

#[test]
fn history_defaults_collapsed_and_toggles_on_click() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    assert!(
        harness
            .element_rect("luau:kylver.power:battery_usage_chart")
            .is_none()
    );
    assert!(
        harness
            .element_rect("luau:kylver.power:power_stats_grid")
            .is_none()
    );
    let toggle = harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:power_history_toggle"))
        .expect("history disclosure button");
    assert_eq!(toggle.role, "button");
    assert_eq!(
        toggle.accessible_name.as_deref(),
        Some("History & power readings")
    );
    let collapsed_h = card(&harness)[3];

    assert!(harness.click_key("luau:kylver.power:power_history_toggle"));
    assert!(
        harness
            .element_rect("luau:kylver.power:battery_usage_chart")
            .is_some()
    );
    assert!(
        harness
            .element_rect("luau:kylver.power:power_stats_grid")
            .is_some()
    );
    assert!(card(&harness)[3] > collapsed_h);

    assert!(harness.click_key("luau:kylver.power:power_history_toggle"));
    assert!(
        harness
            .element_rect("luau:kylver.power:battery_usage_chart")
            .is_none()
    );
    assert_eq!(card(&harness)[3], collapsed_h);
}

#[test]
fn panel_contains_zero_hidden_session_stops() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    for _ in 0..10 {
        harness.press_key(Key::Tab);
        assert_no_session_buttons(&harness);
    }
    assert!(harness.click_key("luau:kylver.power:power_history_toggle"));
    for _ in 0..10 {
        harness.press_key(Key::Tab);
        assert_no_session_buttons(&harness);
    }
}

#[test]
fn short_popup_scrolls_expanded_panel_to_charging_without_crossing_the_bar() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Bottom, (1280.0, 480.0));
    assert!(harness.click_key("luau:kylver.power:power_history_toggle"));
    let [x, y, w, h] = card(&harness);
    let before = harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:charging_card"))
        .expect("charging card");
    assert!(
        before.rect[1] + before.rect[3] > y + h && before.visible != before.rect,
        "expanded charging card should overflow 480px viewport: {before:?} card={:?}",
        [x, y, w, h]
    );
    harness.scroll_point(x + w * 0.5, y + h * 0.5, 0.0, -1000.0);
    assert_eq!(card(&harness), [x, y, w, h]);
    let after = harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:charging_card"))
        .expect("charging card after scroll");
    assert_eq!(after.visible, after.rect);
}

#[test]
fn floating_right_bar_keeps_charging_controls_within_narrow_card() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Right, (320.0, 600.0));
    let mut config = harness.hub().snapshot().config;
    config.bar.floating = true;
    config.bar.floating_margin_x = 64.0;
    harness.hub().set_config(config);
    harness.settle();
    let [x, y, w, h] = card(&harness);
    assert_eq!(w, 208.0);
    let charging = harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:charging_card"))
        .expect("charging card");
    assert!(charging.rect[0] >= x && charging.rect[0] + charging.rect[2] <= x + w);
    assert!(charging.rect[1] >= y && charging.rect[1] + charging.rect[3] <= y + h);
    assert_no_session_buttons(&harness);
}

#[test]
fn batteryless_power_button_names_the_active_profile() {
    let harness = popup(FixtureProfile::Minimal, BarEdge::Top, (1280.0, 720.0));
    let label = power_button_label(&harness);
    assert!(
        label.contains("Power") && !label.contains("Session") && label.contains("Balanced"),
        "{label}"
    );
    assert!(
        harness
            .element_rect("luau:kylver.power:power_history_disclosure")
            .is_none()
    );
    assert!(
        harness
            .element_rect("luau:kylver.power:charging_card")
            .is_none()
    );
    assert_no_session_buttons(&harness);
}

#[test]
fn ac_charging_and_square_mode_render_cleanly() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    harness.trigger_event(
        "power.changed",
        json!({
            "available": true,
            "on_battery": false,
            "battery": {
                "is_present": true,
                "percentage": 62.0,
                "state": "charging",
                "time_to_full": 45 * 60,
                "time_to_empty": 0,
                "energy": 38.7,
                "energy_rate": 28.4,
                "energy_full": 62.4,
                "energy_full_design": 66.0,
                "capacity": 94.5
            }
        }),
    );
    harness
        .hub()
        .apply_theme_toml("roundness = 0\n")
        .expect("apply square theme");
    harness.settle();
    let elements = harness.elements();
    assert!(elements.iter().any(|el| el.text.as_deref() == Some("62%")));
    assert!(
        elements
            .iter()
            .any(|el| el.text.as_deref() == Some("45m to full"))
    );
    assert!(
        elements
            .iter()
            .any(|el| el.text.as_deref() == Some("Charging"))
    );
    let card_el = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("luau-panel-card:kylver.power"))
        .expect("power card");
    assert_eq!(
        card_el.radius, 0.0,
        "square mode must use 0px corner radius"
    );
    let charging_el = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:charging_card"))
        .expect("charging card");
    assert_eq!(
        charging_el.radius, 0.0,
        "square mode must use 0px radius on charging card"
    );
    assert_no_session_buttons(&harness);
}

#[test]
fn large_text_scale_keeps_disclosure_and_charging_inside_card() {
    let mut harness = popup(FixtureProfile::Rich, BarEdge::Top, (1440.0, 900.0));
    harness.hub().set_text_size(18.0).expect("set 18px text");
    harness.settle();
    let [x, y, w, h] = card(&harness);
    let elements = harness.elements();
    let disclosure = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:power_history_toggle"))
        .expect("history toggle");
    assert!(disclosure.rect[0] >= x && disclosure.rect[0] + disclosure.rect[2] <= x + w);
    assert!(disclosure.rect[1] >= y && disclosure.rect[1] + disclosure.rect[3] <= y + h);
    let charging = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("luau:kylver.power:charging_card"))
        .expect("charging card");
    assert!(charging.rect[0] >= x && charging.rect[0] + charging.rect[2] <= x + w);
    assert!(charging.rect[1] >= y && charging.rect[1] + charging.rect[3] <= y + h);
    assert_no_session_buttons(&harness);
}

#[test]
fn read_only_charge_controls_share_one_wrapped_hint() {
    let harness = popup(FixtureProfile::Stress, BarEdge::Top, (1280.0, 720.0));
    let [x, _, w, _] = card(&harness);
    let elements = harness.elements();
    let mut hints = elements
        .iter()
        .filter(|el| el.text.as_deref().is_some_and(|s| s.contains("udev")));
    let hint = hints.next().expect("permissions guidance");
    assert!(hints.next().is_none());
    assert!(hint.wrap && !hint.text_cut);
    assert!(hint.rect[0] > x && hint.rect[0] + hint.rect[2] < x + w);
    for name in ["Battery Saver", "Top up to 100% once", "60%", "80%", "90%"] {
        let control = elements
            .iter()
            .find(|el| el.accessible_name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing {name}"));
        assert!(control.disabled, "{name} should be disabled");
    }
    assert_no_session_buttons(&harness);
}
