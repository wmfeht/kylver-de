// SPDX-License-Identifier: MIT

//! Offline regressions for Bluetooth discovery, device actions and battery badges.

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use kylver_tokens::{Rgba, ThemeTone};
use rune::ElementInfo;

fn popup(profile: FixtureProfile, scale: f32, edge: BarEdge) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (1280.0, 720.0),
        scale,
        edge: Some(edge),
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_panel: Some("kylver.bluetooth".into()),
        ..HarnessConfig::default()
    })
    .expect("offline Bluetooth panel")
}

fn element<'a>(panel: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    let key = format!("luau:kylver.bluetooth:bt_{key}");
    panel
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn device<'a>(panel: &'a [ElementInfo], action: &str, suffix: &str) -> &'a ElementInfo {
    element(panel, &format!("{action}:AA:BB:CC:11:22:{suffix}"))
}

fn text<'a>(panel: &'a [ElementInfo], fragment: &str) -> &'a ElementInfo {
    panel
        .iter()
        .find(|el| el.text.as_deref().is_some_and(|s| s.contains(fragment)))
        .unwrap_or_else(|| panic!("missing {fragment}"))
}

fn assert_trailing_action(row: &ElementInfo, label: &ElementInfo, action: &ElementInfo) {
    let [x, y, w, h] = row.rect;
    let [ax, ay, aw, ah] = action.rect;
    assert!(aw > 0.0 && aw < w / 3.0);
    assert!((x + w - ax - aw - 10.0).abs() <= 1.0);
    assert!((y + h / 2.0 - ay - ah / 2.0).abs() <= 1.0);
    assert!(label.rect[2] > 0.0 && !label.text_cut, "{:?}", label.text);
    assert!(label.rect[0] >= x && label.rect[0] + label.rect[2] < ax);
    assert!((y..y + h).contains(&label.rect[1]));
    assert_eq!(label.visible, label.rect);
    assert_eq!(action.visible, action.rect);
}

#[test]
fn discovery_and_pair_buttons_leave_status_names_and_signal_readable() {
    for scale in [1.0, 2.0] {
        let idle = popup(FixtureProfile::Rich, scale, BarEdge::Top).elements();
        let panel = popup(FixtureProfile::Stress, scale, BarEdge::Top).elements();
        for (elements, button, status) in [
            (&idle, "Scan", "Discovery idle"),
            (&panel, "Stop", "Scanning for nearby devices"),
        ] {
            let scan = element(elements, "scan_btn");
            assert_eq!(scan.accessible_name.as_deref(), Some(button));
            assert_trailing_action(
                element(elements, "discovery_bar"),
                text(elements, status),
                scan,
            );
        }
        for (suffix, name) in [("55", "JBL Flip 6"), ("66", "Xbox Wireless Controller")] {
            let row = device(&panel, "dev_available", suffix);
            let pair = device(&panel, "pair", suffix);
            let meta = text(&panel, &format!("AA:BB:CC:11:22:{suffix}"));
            assert!(meta.text.as_deref().expect("signal").contains("dBm"));
            assert_trailing_action(row, text(&panel, name), pair);
            assert_trailing_action(row, meta, pair);
        }
    }
}

#[test]
fn pair_clicks_report_the_target_device_offline() {
    let mut harness = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    for (suffix, name) in [("55", "JBL Flip 6"), ("66", "Xbox Wireless Controller")] {
        assert!(harness.click_key(&format!(
            "luau:kylver.bluetooth:bt_pair:AA:BB:CC:11:22:{suffix}"
        )));
        let panel = harness.elements();
        let feedback = text(&panel, &format!("Failed to pair with {name}"));
        assert_eq!(feedback.visible, feedback.rect);
    }
}

#[test]
fn bluetooth_and_device_actions_have_spoken_names() {
    for edge in [BarEdge::Top, BarEdge::Left] {
        let panel = popup(FixtureProfile::Stress, 1.0, edge).elements();
        let bar = panel
            .iter()
            .find(|el| el.key.as_deref() == Some("luau-bar:kylver.bluetooth:bt_bar_btn"))
            .expect("Bluetooth button");
        assert!(
            bar.accessible_name
                .as_deref()
                .expect("bar label")
                .starts_with("Bluetooth")
        );
        let switch = element(&panel, "power_toggle");
        assert_eq!(switch.role, "switch");
        assert_eq!(switch.accessible_name.as_deref(), Some("Bluetooth power"));
        for (action, suffix, name) in [
            ("primary", "34", "Disconnect MX Master 3S"),
            ("disconnect", "34", "Disconnect MX Master 3S"),
            ("primary", "44", "Connect to Keychron K3"),
            ("connect", "44", "Connect to Keychron K3"),
            ("more", "44", "Show options for Keychron K3"),
            ("primary", "55", "Pair and connect to JBL Flip 6"),
            ("pair", "55", "Pair and connect to JBL Flip 6"),
            ("pair", "66", "Pair and connect to Xbox Wireless Controller"),
        ] {
            assert_eq!(
                device(&panel, action, suffix).accessible_name.as_deref(),
                Some(name)
            );
        }
    }
}

fn assert_chevron(panel: &[ElementInfo], suffix: &str, glyph: &str) {
    let [x, y, w, h] = device(panel, "more", suffix).rect;
    let icon = panel
        .iter()
        .find(|el| el.text.as_deref() == Some(glyph) && (y..y + h).contains(&el.rect[1]))
        .expect("options chevron");
    let [left, top, width, height] = icon.rect;
    assert!((left + width / 2.0 - x - w / 2.0).abs() <= 1.0);
    assert!((top + height / 2.0 - y - h / 2.0).abs() <= 1.0);
}

#[test]
fn options_center_chevrons_and_keep_forget_confirmation_in_the_device_card() {
    for scale in [1.0, 2.0] {
        let mut harness = popup(FixtureProfile::Rich, scale, BarEdge::Top);
        assert_chevron(&harness.elements(), "33", "󰅀");
        assert_chevron(&harness.elements(), "44", "󰅀");
        assert!(harness.click_key("luau:kylver.bluetooth:bt_more:AA:BB:CC:11:22:33"));
        let panel = harness.elements();
        assert_chevron(&panel, "33", "󰅃");
        assert_actions(&panel, &[("trust", "Untrust"), ("forget", "Forget")]);
        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget:AA:BB:CC:11:22:33"));
        assert_actions(
            &harness.elements(),
            &[
                ("trust", "Untrust"),
                ("forget_cancel", "Cancel"),
                ("forget_confirm", "Confirm"),
            ],
        );
        assert!(!text(&harness.elements(), "Confirm Forget").text_cut);

        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget_cancel:AA:BB:CC:11:22:33"));
        assert_actions(&harness.elements(), &[("forget", "Forget")]);
        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget:AA:BB:CC:11:22:33"));
        assert!(harness.click_key("luau:kylver.bluetooth:bt_forget_confirm:AA:BB:CC:11:22:33"));
        let panel = harness.elements();
        let feedback = text(&panel, "Failed to forget Sony WH-1000XM5");
        assert_eq!(feedback.visible, feedback.rect);
    }
}

fn assert_actions(panel: &[ElementInfo], actions: &[(&str, &str)]) {
    let [x, y, w, h] = device(panel, "dev_actions", "33").rect;
    let [card_x, _, card_w, _] = device(panel, "dev_connected", "33").rect;
    assert!(x >= card_x && x + w <= card_x + card_w);
    let mut left = x;
    for (action, verb) in actions {
        let button = device(panel, action, "33");
        let [bx, by, bw, bh] = button.rect;
        assert!(bx >= left && bx + bw <= x + w && by >= y && by + bh <= y + h);
        assert_eq!(button.visible, button.rect);
        let label = button.accessible_name.as_deref().expect("action name");
        assert!(
            label.starts_with(verb) && label.contains("Sony WH-1000XM5"),
            "{label}"
        );
        left = bx + bw;
    }
}

#[test]
fn normal_and_low_battery_percentages_contrast_with_their_badges() {
    let harness = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    assert_battery_contrast(&harness);
}

#[test]
fn battery_percentages_remain_legible_in_darker_kylver_light() {
    let mut harness = popup(FixtureProfile::Stress, 1.0, BarEdge::Top);
    let hub = harness.hub();
    let mut config = hub.snapshot().config;
    config
        .theme_variants
        .insert("kylver-light".into(), ThemeTone::Darker);
    hub.set_config(config);
    hub.preview_theme_preset(Some("kylver-light"))
        .expect("light preview");
    harness.settle();
    assert_battery_contrast(&harness);
}

fn assert_battery_contrast(harness: &HeadlessHarness) {
    let panel = harness.elements();
    let png = harness.render_software_png().expect("render panel");
    let image = image::load_from_memory(&png)
        .expect("decode panel")
        .to_rgba8();
    let pixel = |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    for suffix in ["33", "34"] {
        let [x, y, w, h] = device(&panel, "battery", suffix).rect;
        let background = pixel((x + 3.0) as u32, (y + h / 2.0) as u32);
        // Sample the percentage only, excluding the glyph and the rounded border.
        let mut contrast = 0.0_f32;
        for row in (y + 3.0) as u32..(y + h - 3.0) as u32 {
            for col in (x + w / 2.0) as u32..(x + w - 6.0) as u32 {
                contrast = contrast.max(pixel(col, row).contrast_ratio(background));
            }
        }
        assert!(contrast >= 4.5, "battery {suffix}: {contrast}:1");
    }
}
