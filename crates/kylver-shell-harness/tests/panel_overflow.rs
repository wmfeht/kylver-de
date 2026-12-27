// SPDX-License-Identifier: MIT

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::ElementInfo;

struct PanelCase {
    ext_id: &'static str,
    scroll_key: &'static str,
    end_key: &'static str,
    viewport_size: (f32, f32),
}

fn popup(ext_id: &str, profile: FixtureProfile, viewport_size: (f32, f32)) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        edge: Some(BarEdge::Top),
        viewport_size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_panel: Some(ext_id.into()),
        ..HarnessConfig::default()
    })
    .expect("open quick panel")
}

fn find_el(elements: &[ElementInfo], key: &str) -> ElementInfo {
    elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .clone()
}

fn find_scrollbar_parts(elements: &[ElementInfo], scroll_key: &str) -> (ElementInfo, ElementInfo) {
    let bar_key = format!("{scroll_key}:scrollbar");
    let bar = find_el(elements, &bar_key);
    let bar_idx = elements
        .iter()
        .position(|el| !el.exiting && el.key.as_deref() == Some(&bar_key))
        .expect("scrollbar index");
    let thumb = elements[bar_idx..]
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some("thumb"))
        .expect("scrollbar thumb")
        .clone();
    (bar, thumb)
}

fn scroll_to_end(harness: &mut HeadlessHarness, scroll_key: &str) {
    let rect = find_el(&harness.elements(), scroll_key).rect;
    let cx = rect[0] + rect[2] * 0.5;
    let cy = rect[1] + rect[3] * 0.5;
    for _ in 0..4 {
        harness.scroll_point(cx, cy, 0.0, -1200.0);
    }
}

fn assert_thumb_moves_to_bottom(case: &PanelCase) {
    let mut harness = popup(case.ext_id, FixtureProfile::Stress, case.viewport_size);
    let top_elements = harness.elements();
    let card = find_el(&top_elements, &format!("luau-panel-card:{}", case.ext_id));
    let (bar_top, thumb_top) = find_scrollbar_parts(&top_elements, case.scroll_key);
    assert!(
        bar_top.opacity > 0.9,
        "{} overflow bar must show at rest",
        case.ext_id
    );
    assert!(thumb_top.rect[3] > 0.0 && thumb_top.rect[3] < bar_top.rect[3]);
    assert!(thumb_top.rect[0] + thumb_top.rect[2] <= card.rect[0] + card.rect[2]);

    scroll_to_end(&mut harness, case.scroll_key);
    let bot_elements = harness.elements();
    let (bar_bot, thumb_bot) = find_scrollbar_parts(&bot_elements, case.scroll_key);
    assert!(bar_bot.opacity > 0.9);
    assert!(
        thumb_bot.rect[1] > thumb_top.rect[1],
        "{} thumb must move down",
        case.ext_id
    );
    let track_end = bar_bot.rect[1] + bar_bot.rect[3] - 4.0;
    let thumb_end = thumb_bot.rect[1] + thumb_bot.rect[3];
    assert!(
        (thumb_end - track_end).abs() <= 1.5,
        "{} thumb end {thumb_end} != track end {track_end}",
        case.ext_id
    );
    let end_el = find_el(&bot_elements, case.end_key);
    assert_eq!(
        end_el.visible, end_el.rect,
        "{} clipped at bottom",
        case.end_key
    );
}

#[test]
fn overflowing_quick_panels_show_resting_thumb_that_reaches_bottom_at_600px() {
    assert_thumb_moves_to_bottom(&PanelCase {
        ext_id: "kylver.network",
        scroll_key: "luau-panel-scroll:kylver.network",
        end_key: "luau:kylver.network:wifi_list_scroll",
        viewport_size: (1024.0, 600.0),
    });

    let mut monitor = popup("kylver.monitor", FixtureProfile::Stress, (1024.0, 600.0));
    let (bar_collapsed, _) =
        find_scrollbar_parts(&monitor.elements(), "luau-panel-scroll:kylver.monitor");
    assert!(
        bar_collapsed.opacity < 0.01,
        "collapsed monitor panel should fit at 600px"
    );
    assert!(monitor.click_key("luau:kylver.monitor:display_details_toggle"));
    let top_elements = monitor.elements();
    let (bar_top, thumb_top) =
        find_scrollbar_parts(&top_elements, "luau-panel-scroll:kylver.monitor");
    assert!(
        bar_top.opacity > 0.9,
        "expanded monitor panel must show overflow bar at 600px"
    );
    scroll_to_end(&mut monitor, "luau-panel-scroll:kylver.monitor");
    let bot_elements = monitor.elements();
    let (_, thumb_bot) = find_scrollbar_parts(&bot_elements, "luau-panel-scroll:kylver.monitor");
    assert!(thumb_bot.rect[1] > thumb_top.rect[1]);
    let end_el = find_el(&bot_elements, "luau:kylver.monitor:monitor_layout_canvas");
    assert_eq!(
        end_el.visible, end_el.rect,
        "monitor_layout_canvas clipped at bottom"
    );

    let mut power = popup("kylver.power", FixtureProfile::Stress, (1024.0, 600.0));
    let (bar_collapsed, _) =
        find_scrollbar_parts(&power.elements(), "luau-panel-scroll:kylver.power");
    assert!(
        bar_collapsed.opacity < 0.01,
        "collapsed power panel should fit at 600px"
    );
    assert!(power.click_key("luau:kylver.power:power_history_toggle"));
    let top_elements = power.elements();
    let (bar_top, thumb_top) =
        find_scrollbar_parts(&top_elements, "luau-panel-scroll:kylver.power");
    assert!(
        bar_top.opacity > 0.9,
        "expanded power panel must show overflow bar at 600px"
    );
    scroll_to_end(&mut power, "luau-panel-scroll:kylver.power");
    let bot_elements = power.elements();
    let (_, thumb_bot) = find_scrollbar_parts(&bot_elements, "luau-panel-scroll:kylver.power");
    assert!(thumb_bot.rect[1] > thumb_top.rect[1]);
    let end_el = find_el(&bot_elements, "luau:kylver.power:charging_card");
    assert_eq!(
        end_el.visible, end_el.rect,
        "charging_card clipped at bottom"
    );
}

#[test]
fn notifications_scrollbar_stops_above_fixed_settings_action_at_600px() {
    let mut harness = popup(
        "kylver.notifications",
        FixtureProfile::Stress,
        (1024.0, 600.0),
    );
    let scroll_key = "luau:kylver.notifications:notif_panel_scroll";
    let top_elements = harness.elements();
    let (bar, thumb_top) = find_scrollbar_parts(&top_elements, scroll_key);
    let settings = find_el(
        &top_elements,
        "luau:kylver.notifications:notif_settings_btn",
    );
    assert!(bar.opacity > 0.9);
    assert!(bar.rect[1] + bar.rect[3] < settings.rect[1]);

    scroll_to_end(&mut harness, scroll_key);
    let bot_elements = harness.elements();
    let (bar_bot, thumb_bot) = find_scrollbar_parts(&bot_elements, scroll_key);
    assert!(thumb_bot.rect[1] > thumb_top.rect[1]);
    assert!(bar_bot.rect[1] + bar_bot.rect[3] < settings.rect[1]);
    let settings_after = find_el(
        &bot_elements,
        "luau:kylver.notifications:notif_settings_btn",
    );
    assert_eq!(settings_after.visible, settings_after.rect);
}

#[test]
fn rich_768px_hides_scrollbar_when_fit_and_shows_it_when_monitor_expands() {
    for (ext_id, scroll_key, should_overflow) in [
        ("kylver.power", "luau-panel-scroll:kylver.power", false),
        ("kylver.network", "luau-panel-scroll:kylver.network", false),
        (
            "kylver.audio",
            "luau:kylver.audio:audio_panel_scroll",
            false,
        ),
        ("kylver.monitor", "luau-panel-scroll:kylver.monitor", false),
    ] {
        let mut harness = popup(ext_id, FixtureProfile::Rich, (1366.0, 768.0));
        let elements = harness.elements();
        let (bar, _) = find_scrollbar_parts(&elements, scroll_key);
        if should_overflow {
            assert!(
                bar.opacity > 0.9,
                "{ext_id} should show overflow cue at 768px"
            );
        } else {
            assert!(
                bar.opacity < 0.01,
                "{ext_id} should hide overflow cue when content fits"
            );
        }
        if ext_id == "kylver.monitor" {
            assert!(harness.click_key("luau:kylver.monitor:display_details_toggle"));
            let (expanded_bar, _) = find_scrollbar_parts(&harness.elements(), scroll_key);
            assert!(
                expanded_bar.opacity > 0.9,
                "expanded monitor panel should show overflow cue at 768px"
            );
        }
    }
}

#[test]
fn quick_panels_avoid_repeated_brightness_estimate_and_scanning_labels() {
    let monitor = popup("kylver.monitor", FixtureProfile::Stress, (1024.0, 600.0)).elements();
    let pct_45 = monitor
        .iter()
        .filter(|el| el.text.as_deref() == Some("45%"))
        .count();
    assert_eq!(pct_45, 1, "selected DP-1 brightness should appear once");

    let power = popup("kylver.power", FixtureProfile::Stress, (1024.0, 600.0)).elements();
    let estimates = power
        .iter()
        .filter(|el| el.text.as_deref().is_some_and(|t| t.contains("24m")))
        .count();
    assert_eq!(estimates, 1, "battery time estimate should appear once");

    let bt = popup("kylver.bluetooth", FixtureProfile::Stress, (1024.0, 600.0)).elements();
    let scanning = bt
        .iter()
        .filter(|el| el.text.as_deref().is_some_and(|t| t.contains("Scanning")))
        .count();
    assert_eq!(scanning, 1, "Bluetooth panel should announce scanning once");
}
