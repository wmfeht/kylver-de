// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{BarLayoutConfig, BarZone};

fn compact_five_zone_layout() -> BarLayoutConfig {
    BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: vec!["kylver.media".to_owned()],
        center: vec!["kylver.clock".to_owned()],
        center_end: vec!["kylver.indicators".to_owned()],
        right: vec![
            "kylver.tray".to_owned(),
            "kylver.keyboard-layout".to_owned(),
            "kylver.bluetooth".to_owned(),
            "kylver.audio".to_owned(),
            "kylver.network".to_owned(),
            "kylver.notifications".to_owned(),
            "kylver.power".to_owned(),
        ],
    }
}

fn stress_bar(edge: BarEdge) -> HeadlessHarness {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (960.0, 540.0),
        edge: Some(edge),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("stress bar");
    let mut config = harness.live_state.hub.snapshot().config;
    config.bar.layout = Some(compact_five_zone_layout());
    harness.live_state.hub.set_config(config);
    harness.settle();
    harness
}

fn control_sizes(harness: &HeadlessHarness, edge: BarEdge) -> [f32; 3] {
    ["kylver.workspaces", "kylver.clock", "kylver.power"].map(|id| {
        let rect = harness.anchor_rect(id).expect("visible control");
        if edge.is_vertical() {
            rect.height
        } else {
            rect.width
        }
    })
}

fn check_workspace_strip(edge: BarEdge, layout: BarLayoutConfig) -> HeadlessHarness {
    let mut harness = stress_bar(edge);
    let natural = control_sizes(&harness, edge);
    let mut config = harness.live_state.hub.snapshot().config;
    config.bar.layout = Some(layout);
    harness.live_state.hub.set_config(config);
    harness.settle();

    assert_eq!(control_sizes(&harness, edge), natural, "{edge:?}");
    let strip = harness.anchor_rect("kylver.workspaces").expect("strip");
    assert!(harness.click_key("luau-bar:kylver.workspaces:ws-8"));
    assert_eq!(harness.telemetry()["active_workspace"], 8, "{strip:?}");
    let before = harness.telemetry()["active_layout"].clone();
    assert!(harness.click_key("luau-bar:kylver.workspaces:ws-layout-badge"));
    let after = harness.telemetry();
    assert_ne!(after["active_layout"], before, "{strip:?}");
    assert!(after["active_popout"].is_null());
    harness
}

fn workspace_layout() -> BarLayoutConfig {
    let compact = compact_five_zone_layout();
    BarLayoutConfig {
        center: compact.center,
        center_end: compact.left,
        right: compact.right,
        ..Default::default()
    }
}

fn mirrored(mut layout: BarLayoutConfig) -> BarLayoutConfig {
    std::mem::swap(&mut layout.left, &mut layout.right);
    std::mem::swap(&mut layout.center_begin, &mut layout.center_end);
    layout
}

#[test]
fn center_end_workspaces_fit_between_clock_and_tray() {
    check_workspace_strip(BarEdge::Left, workspace_layout());
}

#[test]
fn center_begin_workspaces_fit_between_tray_and_clock() {
    check_workspace_strip(BarEdge::Left, mirrored(workspace_layout()));
}

fn check_both_neighbors(layout: BarLayoutConfig, neighbors: [&str; 2]) {
    for edge in [BarEdge::Left, BarEdge::Top] {
        let mut harness = check_workspace_strip(edge, layout.clone());
        let position = |id| {
            let rect = harness.anchor_rect(id).expect("visible neighbor");
            if edge.is_vertical() { rect.y } else { rect.x }
        };
        let [before, after] = neighbors.map(position);
        let clock = position("kylver.clock");
        assert!(before < clock && clock < after, "{edge:?}: {neighbors:?}");
        for id in ["kylver.power", "kylver.clock"] {
            assert!(harness.click_extension(id));
            assert_eq!(harness.telemetry()["active_popout"], id, "{edge:?}");
            harness.press_key(rune::Key::Escape);
        }
    }
}

fn power_and_workspaces() -> BarLayoutConfig {
    let mut layout = workspace_layout();
    assert!(layout.move_to_zone("kylver.power", BarZone::CenterBegin));
    layout
}

#[test]
fn power_before_clock_leaves_room_for_workspace_strip() {
    check_both_neighbors(
        power_and_workspaces(),
        ["kylver.power", "kylver.workspaces"],
    );
}

#[test]
fn power_after_clock_leaves_room_for_workspace_strip() {
    check_both_neighbors(
        mirrored(power_and_workspaces()),
        ["kylver.workspaces", "kylver.power"],
    );
}

#[test]
fn collapsed_indicators_release_their_popup_anchor_until_visible_again() {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size: (1280.0, 540.0),
        edge: Some(BarEdge::Top),
        embedded_fonts: true,
        extensions_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")),
        ..HarnessConfig::default()
    })
    .expect("wide stress bar");
    let mut config = harness.live_state.hub.snapshot().config;
    config.bar.layout = Some(compact_five_zone_layout());
    harness.live_state.hub.set_config(config);
    harness.settle();
    let id = "kylver.indicators";
    assert!(harness.anchor_rect(id).is_some());
    harness.set_scene("bar-left");
    let rect = harness
        .element_rect("luau-bar-anchor:kylver.indicators")
        .expect("collapsed indicators");
    assert_eq!(rect[3], 0.0);
    assert_eq!(harness.anchor_rect(id), None);
    harness.set_scene("bar");
    assert!(harness.anchor_rect(id).is_some());
}
