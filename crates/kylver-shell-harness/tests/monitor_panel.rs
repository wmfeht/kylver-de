// SPDX-License-Identifier: MIT

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::{ElementInfo, Key};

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

fn has_element(harness: &HeadlessHarness, key: &str) -> bool {
    let key = format!("luau:kylver.monitor:{key}");
    harness
        .elements()
        .into_iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(&key))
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

fn expand_details(harness: &mut HeadlessHarness) {
    assert!(harness.click_key("luau:kylver.monitor:display_details_toggle"));
}

fn check_scroll(mut harness: HeadlessHarness, edge: BarEdge, height: f32) -> HeadlessHarness {
    let [_, y, _, h] = card(&harness);
    let clearance = if edge == BarEdge::Top {
        y
    } else {
        height - y - h
    };
    assert!(clearance >= 38.0 && y >= 8.0 && y + h <= height - 8.0);
    assert_visible(&harness, "display_details_disclosure");
    assert!(!has_element(&harness, "rotate_btn"));
    assert!(!has_element(&harness, "monitor_layout_canvas"));

    expand_details(&mut harness);
    assert!(has_element(&harness, "rotate_btn"));
    let [x, y, w, h] = card(&harness);
    let scroll =
        |panel: &mut HeadlessHarness| panel.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, -520.0);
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
    assert!(!has_element(&harness, "rotation_menu"));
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
    expand_details(&mut harness);
    let [x, y, w, h] = card(&harness);
    harness.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, -520.0);
    harness
}

fn assert_selected(harness: &HeadlessHarness, selected: &str, other: &str) {
    assert!(has_element(harness, &format!("selected_check:{selected}")));
    assert!(!has_element(harness, &format!("selected_check:{other}")));
}

#[test]
fn clicking_a_display_selects_it_without_snapping_its_offset() {
    let mut harness = arrangement(BarEdge::Top);
    let before = harness.hub().snapshot();
    assert_eq!(before.compositor.outputs()[1].y, 120);
    assert!(harness.click_key("luau:kylver.monitor:monitor_layout_box_2"));
    assert_selected(&harness, "eDP-1", "DP-1");
    assert!(has_element(&harness, "brightness_slider:eDP-1"));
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
    assert_selected(&harness, "eDP-1", "DP-1");
    assert!(has_element(&harness, "brightness_slider:eDP-1"));
}

#[test]
fn named_tracks_have_one_readout_no_blank_header_and_balanced_insets() {
    let harness = popup(FixtureProfile::Stress, BarEdge::Top, (1280.0, 720.0));
    let [x, _, w, _] = card(&harness);
    assert!(!has_element(&harness, "multi_brightness_slider:DP-1"));
    assert!(!has_element(&harness, "multi_brightness_slider:eDP-1"));
    for (key, name) in [
        ("brightness_slider:DP-1", "Brightness for DP-1"),
        ("brightness_slider:eDP-1", "Brightness for eDP-1"),
        ("night_light_temp_slider", "Night Light temperature"),
        ("text_size_slider", "Text size"),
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
        .filter(|el| el.text.as_deref() == Some("3200 K"))
        .count();
    assert_eq!(readouts, 1);
}

#[test]
fn night_light_pointer_drags_agree_on_kelvin() {
    let mut harness = popup(FixtureProfile::Stress, BarEdge::Top, (1280.0, 720.0));
    let track = "night_light_temp_slider-track";
    let [x, y, w, h] = element(&harness, track).rect;
    let mid = y + h / 2.0;
    let stops = [(0.125, 3000), (0.375, 4000), (0.625, 5000), (1.0, 6500)];
    assert!(!has_element(&harness, "night_light_temp_slider-tick-0"));
    for (fraction, kelvin) in stops {
        let target_x = x + fraction * w;
        harness.drag_points(x + w / 2.0, mid, target_x, mid);
        assert_eq!(harness.hub().snapshot().monitor.night_light_kelvin, kelvin);
        assert_eq!(element(&harness, track).rect, [x, y, w, h]);
        let readout = element(&harness, "night_light_temp_value");
        let label = format!("{kelvin} K");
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

fn text_of(harness: &HeadlessHarness, key: &str) -> Option<String> {
    let target = element(harness, key);
    target.text.or_else(|| {
        harness
            .elements()
            .into_iter()
            .find(|el| {
                !el.exiting
                    && el.text.is_some()
                    && (el.rect[1] - target.rect[1]).abs() <= 1.0
                    && el.rect[0] >= target.rect[0] - 1.0
                    && el.rect[0] + el.rect[2] <= target.rect[0] + target.rect[2] + 1.0
            })
            .and_then(|el| el.text)
    })
}

fn assert_output_readouts(harness: &HeadlessHarness, summary: &str, dp_pct: &str, edp_pct: &str) {
    assert_eq!(
        (
            text_of(harness, "display_details_summary"),
            text_of(harness, "brightness_value:DP-1"),
            text_of(harness, "brightness_value:eDP-1"),
        ),
        (
            Some(summary.to_owned()),
            Some(dp_pct.to_owned()),
            Some(edp_pct.to_owned()),
        )
    );
}

fn maybe_snap(harness: &mut HeadlessHarness, filename: &str) {
    if let Some(dir) = std::env::var_os("MONITOR_SNAP_DIR") {
        let out = std::path::PathBuf::from(dir).join(filename);
        let png = harness.render_software_png().expect("render monitor png");
        std::fs::write(&out, png).expect("write monitor png");
    }
}

fn check_expanded_details(harness: &mut HeadlessHarness) {
    let before_outputs = harness.hub().snapshot().compositor.outputs().to_vec();
    expand_details(harness);
    harness.advance(std::time::Duration::from_secs(1));
    harness.settle();
    for key in [
        "scale_pills",
        "resolution_pills",
        "refresh_pills",
        "monitor_layout_canvas",
    ] {
        assert!(has_element(harness, key), "missing {key}");
    }
    if std::env::var_os("MONITOR_SNAP_DIR").is_some() {
        let [cx, cy, cw, ch] = card(harness);
        harness.scroll_point(cx + cw / 2.0, cy + ch / 2.0, 0.0, -520.0);
        harness.advance(std::time::Duration::from_secs(1));
        harness.settle();
        maybe_snap(harness, "monitor-expanded.png");
    }
    assert_eq!(
        harness.hub().snapshot().compositor.outputs(),
        before_outputs.as_slice()
    );
}

#[test]
fn per_display_sliders_stay_bound_to_their_outputs_and_summary_tracks_selection() {
    let mut harness = popup(FixtureProfile::Stress, BarEdge::Top, (320.0, 540.0));
    assert_visible(&harness, "display_details_disclosure");
    assert_selected(&harness, "DP-1", "eDP-1");
    assert_output_readouts(&harness, "DP-1 · 320×540 · 144 Hz", "45%", "60%");

    let [sx, sy, sw, sh] = element(&harness, "brightness_slider:eDP-1-track").rect;
    harness.drag_points(sx + sw * 0.6, sy + sh / 2.0, sx + sw * 0.25, sy + sh / 2.0);
    assert_selected(&harness, "DP-1", "eDP-1");
    let edp_after = text_of(&harness, "brightness_value:eDP-1").expect("eDP-1 pct");
    assert_ne!(edp_after, "60%");
    assert_output_readouts(&harness, "DP-1 · 320×540 · 144 Hz", "45%", &edp_after);

    assert!(harness.click_key("luau:kylver.monitor:select_monitor:eDP-1"));
    harness.advance(std::time::Duration::from_secs(1));
    harness.settle();
    assert_selected(&harness, "eDP-1", "DP-1");
    maybe_snap(&mut harness, "monitor-edp-selected.png");
    assert_output_readouts(&harness, "eDP-1 · 1920×1200 · 60 Hz", "45%", &edp_after);
    check_expanded_details(&mut harness);
}

#[test]
fn rounded_and_square_modes_keep_layout_stable_without_clipping() {
    let mut metrics_by_mode = Vec::new();
    for (tag, theme_toml) in [
        (
            "rounded-inter",
            "roundness = 1.0\n[typography]\nsans = \"Inter\"\n",
        ),
        (
            "square-firacode",
            "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\n",
        ),
    ] {
        let mut harness = HeadlessHarness::new(HarnessConfig {
            mode: HarnessMode::Offline(FixtureProfile::Stress),
            edge: Some(BarEdge::Top),
            viewport_size: (320.0, 540.0),
            bar_mode: BarMode::LuauStatusBar,
            extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
            embedded_fonts: false,
            open_panel: Some("kylver.monitor".into()),
            ..HarnessConfig::default()
        })
        .expect("open display panel");
        harness
            .hub()
            .apply_theme_toml(theme_toml)
            .expect("apply theme override");
        let snapshot = harness.hub().snapshot();
        let typo = &snapshot.theme.tokens.typography;
        harness.set_font_families(&typo.sans, &typo.mono);
        harness.advance(std::time::Duration::from_secs(1));
        harness.settle();

        for key in [
            "monitor_hero",
            "brightness_group",
            "all_displays_group",
            "display_details_disclosure",
        ] {
            assert_visible(&harness, key);
        }
        if let Some(dir) = std::env::var_os("MONITOR_SNAP_DIR") {
            let out = std::path::PathBuf::from(dir).join(format!("monitor-{tag}.png"));
            let png = harness.render_software_png().expect("render monitor png");
            std::fs::write(&out, png).expect("write monitor png");
        }
        let readout_w = element(&harness, "brightness_value:DP-1").rect[2];
        metrics_by_mode.push((
            tag,
            element(&harness, "brightness_group").rect,
            element(&harness, "all_displays_group").rect,
            element(&harness, "display_details_disclosure").rect,
            readout_w,
        ));
    }
    assert_eq!(metrics_by_mode[0].1[2], metrics_by_mode[1].1[2]);
    assert_eq!(metrics_by_mode[0].2[2], metrics_by_mode[1].2[2]);
    assert_eq!(metrics_by_mode[0].3[2], metrics_by_mode[1].3[2]);
    assert_ne!(
        metrics_by_mode[0].4, metrics_by_mode[1].4,
        "expected distinct glyph widths between Inter and FiraCode Nerd Font Propo: {} vs {}",
        metrics_by_mode[0].4, metrics_by_mode[1].4
    );
}

#[test]
fn narrow_panel_keeps_everyday_controls_unclipped() {
    let harness = popup(FixtureProfile::Stress, BarEdge::Top, (260.0, 560.0));
    for key in [
        "monitor_hero",
        "brightness_group",
        "brightness_value:DP-1",
        "brightness_value:eDP-1",
        "night_light_toggle",
        "night_light_temp_value",
        "text_size_value",
        "display_details_disclosure",
    ] {
        assert_visible(&harness, key);
    }
    if let Some(dir) = std::env::var_os("MONITOR_SNAP_DIR") {
        let out = std::path::PathBuf::from(dir).join("monitor-narrow.png");
        let png = harness.render_software_png().expect("render narrow png");
        std::fs::write(&out, png).expect("write narrow png");
    }
}

#[test]
fn everyday_controls_are_aligned_and_reachable_by_keyboard() {
    let mut harness = popup(FixtureProfile::Stress, BarEdge::Top, (320.0, 540.0));
    let left_edges = [
        element(&harness, "brightness_slider:DP-1-track").rect[0],
        element(&harness, "brightness_slider:eDP-1-track").rect[0],
        element(&harness, "night_light_title").rect[0],
        element(&harness, "night_light_temp_slider-track").rect[0],
        element(&harness, "text_size_slider-track").rect[0],
    ];
    for edge in left_edges {
        assert!(
            (edge - left_edges[0]).abs() <= 0.5,
            "left edges: {left_edges:?}"
        );
    }
    let right_edges = [
        element(&harness, "brightness_value:DP-1").rect[0]
            + element(&harness, "brightness_value:DP-1").rect[2],
        element(&harness, "brightness_value:eDP-1").rect[0]
            + element(&harness, "brightness_value:eDP-1").rect[2],
        element(&harness, "night_light_toggle").rect[0]
            + element(&harness, "night_light_toggle").rect[2],
        element(&harness, "night_light_temp_value").rect[0]
            + element(&harness, "night_light_temp_value").rect[2],
        element(&harness, "text_size_value").rect[0] + element(&harness, "text_size_value").rect[2],
    ];
    for edge in right_edges {
        assert!(
            (edge - right_edges[0]).abs() <= 0.5,
            "right edges: {right_edges:?}"
        );
    }

    let dp_title_x = element(&harness, "display_title:DP-1").rect[0];
    let edp_title_x = element(&harness, "display_title:eDP-1").rect[0];
    assert!(
        (dp_title_x - edp_title_x).abs() <= 0.5,
        "display titles must align: {dp_title_x} vs {edp_title_x}"
    );

    let mut visited = Vec::new();
    for _ in 0..24 {
        harness.press_key(Key::Tab);
        if let Some(key) = harness.focused_key() {
            visited.push(key.to_owned());
        }
    }
    for expected in [
        "monitor_settings_btn",
        "select_monitor:DP-1",
        "brightness_slider:DP-1-track",
        "select_monitor:eDP-1",
        "brightness_slider:eDP-1-track",
        "night_light_temp_slider-track",
        "text_size_slider-track",
        "display_details_toggle",
    ] {
        let full = format!("luau:kylver.monitor:{expected}");
        assert!(
            visited.contains(&full),
            "expected Tab traversal to focus {full}; visited={visited:?}"
        );
    }
    let mut steps = 0;
    while harness.focused_key() != Some("luau:kylver.monitor:display_details_toggle") {
        harness.press_key(Key::Tab);
        steps += 1;
        assert!(steps < 32, "did not wrap back to display_details_toggle");
    }
    assert!(element(&harness, "display_details_toggle").focused);
}

#[test]
fn escape_closes_rotation_menu_before_dismissing_panel_and_resets_details() {
    let mut harness = arrangement(BarEdge::Top);
    assert!(harness.secondary_click_key("luau:kylver.monitor:monitor_layout_box_2"));
    assert!(has_element(&harness, "rotation_menu"));
    assert!(
        harness
            .element_rect("luau-panel-card:kylver.monitor")
            .is_some()
    );

    harness.press_key(Key::Escape);
    assert!(!has_element(&harness, "rotation_menu"));
    assert!(
        harness
            .element_rect("luau-panel-card:kylver.monitor")
            .is_some(),
        "first Escape should close rotation menu without dismissing the panel"
    );

    harness.press_key(Key::Escape);
    assert!(
        harness
            .element_rect("luau-panel-card:kylver.monitor")
            .is_none(),
        "second Escape should dismiss the panel"
    );

    assert!(harness.click_extension("kylver.monitor"));
    harness.settle();
    assert!(
        harness
            .element_rect("luau-panel-card:kylver.monitor")
            .is_some()
    );
    assert!(!has_element(&harness, "rotation_menu"));
    assert!(!has_element(&harness, "rotate_btn"));
    assert!(!has_element(&harness, "monitor_layout_canvas"));
}
