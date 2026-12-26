// SPDX-License-Identifier: MIT

//! Offline pointer, clipping and slider regressions for the display popup.

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::ElementInfo;

fn popup(profile: FixtureProfile, edge: BarEdge, viewport_size: (f32, f32)) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        edge: Some(edge),
        viewport_size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_panel: Some("kylver.monitor".into()),
        ..HarnessConfig::default()
    })
    .expect("open display panel")
}

fn element(harness: &HeadlessHarness, key: &str) -> ElementInfo {
    let key = format!("luau:kylver.monitor:{key}");
    harness
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn card(harness: &HeadlessHarness) -> [f32; 4] {
    harness
        .element_rect("luau-panel-card:kylver.monitor")
        .expect("display card")
}

fn assert_visible(harness: &HeadlessHarness, key: &str) {
    let el = element(harness, key);
    let [_, y, _, h] = card(harness);
    let [_, top, _, height] = el.rect;
    assert!(height > 0.0 && top > y && top + height < y + h, "{key}");
    assert_eq!(el.visible, el.rect, "{key} clipped");
}

fn check_scroll(mut harness: HeadlessHarness, edge: BarEdge, height: f32) -> HeadlessHarness {
    let [x, y, w, h] = card(&harness);
    let clearance = if edge == BarEdge::Top {
        y
    } else {
        height - y - h
    };
    assert!(clearance >= 38.0 && y >= 8.0 && y + h <= height - 8.0);
    assert_visible(&harness, "rotate_btn");
    let scroll =
        |panel: &mut HeadlessHarness| panel.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, -420.0);
    scroll(&mut harness);
    assert_visible(&harness, "monitor_layout_canvas");
    assert!(harness.secondary_click_key("luau:kylver.monitor:monitor_layout_box_2"));
    scroll(&mut harness);
    assert_eq!(card(&harness), [x, y, w, h]);
    assert_eq!(element(&harness, "monitor_hero").visible[3], 0.0);
    for key in [
        "monitor_layout_canvas",
        "rotation_menu",
        "rotate:0",
        "rotate:3",
    ] {
        assert_visible(&harness, key);
    }
    assert!(harness.click_key("luau:kylver.monitor:rotate:3"));
    let snapshot = harness.hub().snapshot();
    let outputs = snapshot.compositor.outputs();
    assert_eq!(outputs[0].transform, 0);
    assert_eq!(outputs[1].transform, 3);
    assert!(
        harness
            .element_rect("luau:kylver.monitor:rotation_menu")
            .is_none()
    );
    assert_visible(&harness, "monitor_layout_canvas");
    harness
}

#[test]
fn scroll_to_arrangement_and_open_rotation_on_either_edge() {
    for edge in [BarEdge::Top, BarEdge::Bottom] {
        for (profile, size) in [
            (FixtureProfile::Stress, (1280.0, 720.0)),
            (FixtureProfile::Rich, (1366.0, 768.0)),
        ] {
            check_scroll(popup(profile, edge, size), edge, size.1);
        }
    }
}

fn arrangement(edge: BarEdge) -> HeadlessHarness {
    let mut harness = popup(FixtureProfile::Stress, edge, (1280.0, 720.0));
    let [x, y, w, h] = card(&harness);
    harness.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, -420.0);
    harness
}

#[test]
fn clicking_a_display_selects_it_without_snapping_its_offset() {
    let mut harness = arrangement(BarEdge::Top);
    let before = harness.hub().snapshot();
    assert_eq!(before.compositor.outputs()[1].y, 120);
    assert!(harness.click_key("luau:kylver.monitor:monitor_layout_box_2"));
    assert!(
        harness
            .element_rect("luau:kylver.monitor:brightness_slider:eDP-1")
            .is_some()
    );
    assert_eq!(
        harness.hub().snapshot().compositor.outputs(),
        before.compositor.outputs()
    );
}

#[test]
fn dragging_from_canvas_padding_onto_a_display_leaves_the_fixture_intact() {
    let mut harness = arrangement(BarEdge::Top);
    let [left, top, _, _] = element(&harness, "monitor_layout_canvas").rect;
    let [bx, by, bw, bh] = element(&harness, "monitor_layout_box_2").rect;
    let before = harness.hub().snapshot();
    harness.drag_points(left + 4.0, top + 4.0, bx + bw / 2.0, by + bh / 2.0);
    assert_eq!(
        harness.hub().snapshot().compositor.outputs(),
        before.compositor.outputs()
    );
}

#[test]
fn dragging_the_second_display_in_the_scrolled_canvas_selects_and_moves_it() {
    let mut harness = arrangement(BarEdge::Bottom);
    let [left, top, width, height] = element(&harness, "monitor_layout_box_2").rect;
    let cx = left + width / 2.0;
    let cy = top + height / 2.0;
    let before = harness.hub().snapshot();
    harness.drag_points(cx, cy, cx, cy + 32.0);
    let after = harness.hub().snapshot();
    let outputs = after.compositor.outputs();
    assert_eq!(outputs[0], before.compositor.outputs()[0]);
    assert!(outputs[1].y > before.compositor.outputs()[1].y);
    assert!(element(&harness, "monitor_layout_box_2").rect[1] > top);
    assert!(
        harness
            .element_rect("luau:kylver.monitor:brightness_slider:eDP-1")
            .is_some()
    );
}

#[test]
fn named_tracks_have_one_readout_no_blank_header_and_balanced_insets() {
    let harness = popup(FixtureProfile::Stress, BarEdge::Top, (1280.0, 720.0));
    let [x, _, w, _] = card(&harness);
    assert!(
        harness
            .element_rect("luau:kylver.monitor:multi_brightness_slider:DP-1")
            .is_none()
    );
    for (key, name) in [
        ("brightness_slider:DP-1", "Brightness for DP-1"),
        (
            "multi_brightness_slider:eDP-1",
            "Other Displays: Brightness for eDP-1",
        ),
        ("night_light_temp_slider", "Night Light temperature"),
        ("text_size_slider", "Text Size"),
    ] {
        let track = element(&harness, &format!("{key}-track"));
        assert_eq!(track.role, "slider");
        assert_eq!(track.accessible_name.as_deref(), Some(name));
        let [left, top, width, _] = track.rect;
        assert_eq!(top, element(&harness, key).rect[1], "{key} blank header");
        assert_eq!(left - x, x + w - left - width, "{key} insets");
    }
    let readouts = harness
        .elements()
        .into_iter()
        .filter(|el| el.text.as_deref() == Some("3200K"))
        .count();
    assert_eq!(readouts, 1);
}

#[test]
fn night_light_ticks_and_pointer_drags_agree_on_kelvin() {
    let mut harness = popup(FixtureProfile::Stress, BarEdge::Top, (1280.0, 720.0));
    let track = "night_light_temp_slider-track";
    let [x, y, w, h] = element(&harness, track).rect;
    let mid = y + h / 2.0;
    let stops = [(0.125, 3000), (0.375, 4000), (0.625, 5000), (1.0, 6500)];
    for (i, (fraction, kelvin)) in stops.into_iter().enumerate() {
        let [left, _, width, _] =
            element(&harness, &format!("night_light_temp_slider-tick-{i}")).rect;
        let tick = left + width / 2.0;
        assert!((tick - (x + fraction * w)).abs() <= 1.0);
        harness.drag_points(x + w / 2.0, mid, tick, mid);
        assert_eq!(harness.hub().snapshot().monitor.night_light_kelvin, kelvin);
        assert_eq!(element(&harness, track).rect, [x, y, w, h]);
        let readout = element(&harness, "night_light_temp_value");
        let label = format!("{kelvin}K");
        assert!(harness.elements().iter().any(|el| {
            el.rect[1] == readout.rect[1] && el.text.as_deref() == Some(label.as_str())
        }));
    }
    harness.drag_points(x + w / 2.0, mid, x + w * 0.375, mid);
    assert_eq!(harness.hub().snapshot().monitor.night_light_kelvin, 4000);
    let harness = check_scroll(harness, BarEdge::Top, 720.0);
    let snap = harness.hub().snapshot();
    assert_eq!(snap.monitor.night_light_kelvin, 4000);
    let light = snap.compositor.raw().night_light.as_ref().expect("light");
    assert_eq!(light.effective_kelvin, 4000);
}
